use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::window_orchestrator::data_bus_reliability::{
    DataBusApplyResult, DataBusAuthority, DataBusEntityOp, DataBusEntityState,
    DataBusRejectReason, DataBusReliabilityRouter,
};
use crate::window_peer::peer_identity;

/// G-1..G-4: End-to-end Fabric (Authoritative) <-> Rust DataBus Router <-> NeoForge (Mirror)
/// over real Unix Domain Socket IPC, covering:
/// 1. Fabric authoritative create, update, delete
/// 2. NeoForge mirror sync
/// 3. NeoForge unauthorized mutation rejected
/// 4. ACK loss & resend idempotency
/// 5. NeoForge restart & incremental recovery
/// 6. Fabric restart & stale authority session rejection
/// 7. Multi-entity concurrent updates without sequence corruption
#[test]
fn g1_g4_databus_real_uds_fabric_rust_neoforge_authority_ack_recovery_e2e() {
    let dir = std::env::temp_dir().join(format!("g1_databus_uds_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock_path = dir.join("databus.sock");

    let listener = UnixListener::bind(&sock_path).expect("bind UDS listener");
    let router = Arc::new(Mutex::new(DataBusReliabilityRouter::with_session(
        "fabric-sess-1",
        64,
        64,
    )));
    let mirror_store: Arc<Mutex<HashMap<String, DataBusEntityState>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let router_srv = router.clone();
    let server_handle = thread::spawn(move || {
        // Accept 3 UDS connections: Fabric-1, NeoForge-1, Fabric-2 (or reconnect)
        for _ in 0..3 {
            let (stream, _) = listener.accept().expect("accept client");
            let _peer = peer_identity(&stream).expect("kernel peer identity on UDS");
            let r = router_srv.clone();
            thread::spawn(move || {
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                    let kind = v["kind"].as_str().unwrap();
                    let resp = match kind {
                        "publish" => {
                            let req_id = v["request_id"].as_str().unwrap();
                            let sess = v["session_id"].as_str().unwrap();
                            let sender = if v["sender"].as_str().unwrap() == "fabric" {
                                DataBusAuthority::FabricAuthoritative
                            } else {
                                DataBusAuthority::NeoForgeMirror
                            };
                            let ent = v["entity_id"].as_str().unwrap();
                            let exp_seq = v["expected_seq"].as_u64().unwrap();
                            let op = match v["op"].as_str().unwrap() {
                                "delete" => DataBusEntityOp::Delete,
                                _ => DataBusEntityOp::Upsert(
                                    v["payload"].as_str().unwrap_or("").to_owned(),
                                ),
                            };
                            let res = r
                                .lock()
                                .unwrap()
                                .apply_operation(req_id, sess, sender, ent, exp_seq, op);
                            match res {
                                DataBusApplyResult::Applied(ack) => serde_json::json!({
                                    "status": "applied",
                                    "seq": ack.authoritative_seq,
                                    "duplicate": false
                                }),
                                DataBusApplyResult::DuplicateCached(ack) => serde_json::json!({
                                    "status": "duplicate",
                                    "seq": ack.authoritative_seq,
                                    "duplicate": true
                                }),
                                DataBusApplyResult::Rejected(reason) => serde_json::json!({
                                    "status": "rejected",
                                    "reason": format!("{reason:?}")
                                }),
                            }
                        }
                        "recover" => {
                            let since = v["since_global_seq"].as_u64().unwrap();
                            let guard = r.lock().unwrap();
                            let (items, dropped) = guard.recover_since(since);
                            serde_json::json!({
                                "status": "recovered",
                                "latest_global_seq": guard.latest_global_seq(),
                                "dropped": dropped,
                                "items": items.iter().map(|i| serde_json::json!({
                                    "entity_id": i.entity_id,
                                    "seq": i.authoritative_seq,
                                    "payload": i.payload,
                                    "deleted": i.deleted
                                })).collect::<Vec<_>>()
                            })
                        }
                        _ => serde_json::json!({"status": "unknown"}),
                    };
                    let _ = writeln!(writer, "{resp}");
                    let _ = writer.flush();
                    line.clear();
                }
            });
        }
    });

    fn send_rpc(
        reader: &mut BufReader<UnixStream>,
        writer: &mut UnixStream,
        msg: serde_json::Value,
    ) -> serde_json::Value {
        writeln!(writer, "{msg}").unwrap();
        writer.flush().unwrap();
        let mut resp = String::new();
        reader.read_line(&mut resp).unwrap();
        serde_json::from_str(resp.trim()).unwrap()
    }

    // 1. Fabric Publisher connects and creates/updates/deletes entities over UDS
    let fab1 = UnixStream::connect(&sock_path).unwrap();
    let mut fab1_w = fab1.try_clone().unwrap();
    let mut fab1_r = BufReader::new(fab1);

    let r1 = send_rpc(
        &mut fab1_r,
        &mut fab1_w,
        serde_json::json!({
            "kind": "publish", "request_id": "g1-req-1", "session_id": "fabric-sess-1",
            "sender": "fabric", "entity_id": "player-1", "expected_seq": 0,
            "op": "upsert", "payload": "hp=20"
        }),
    );
    assert_eq!(r1["status"], "applied");
    assert_eq!(r1["seq"], 1);

    // 4. ACK loss simulation -> resend same request_id -> idempotent duplicate
    let r1_dup = send_rpc(
        &mut fab1_r,
        &mut fab1_w,
        serde_json::json!({
            "kind": "publish", "request_id": "g1-req-1", "session_id": "fabric-sess-1",
            "sender": "fabric", "entity_id": "player-1", "expected_seq": 0,
            "op": "upsert", "payload": "hp=20"
        }),
    );
    assert_eq!(r1_dup["status"], "duplicate");
    assert_eq!(r1_dup["seq"], 1);

    // 2. NeoForge Mirror connects, pulls state, and 3. attempts unauthorized write (rejected)
    let neo = UnixStream::connect(&sock_path).unwrap();
    let mut neo_w = neo.try_clone().unwrap();
    let mut neo_r = BufReader::new(neo);

    let rec1 = send_rpc(
        &mut neo_r,
        &mut neo_w,
        serde_json::json!({"kind": "recover", "since_global_seq": 0}),
    );
    assert_eq!(rec1["items"].as_array().unwrap().len(), 1);
    for item in rec1["items"].as_array().unwrap() {
        mirror_store.lock().unwrap().insert(
            item["entity_id"].as_str().unwrap().to_owned(),
            DataBusEntityState {
                entity_id: item["entity_id"].as_str().unwrap().to_owned(),
                authoritative_seq: item["seq"].as_u64().unwrap(),
                payload: item["payload"].as_str().unwrap().to_owned(),
                deleted: item["deleted"].as_bool().unwrap(),
            },
        );
    }
    assert_eq!(mirror_store.lock().unwrap()["player-1"].payload, "hp=20");

    let unauth = send_rpc(
        &mut neo_r,
        &mut neo_w,
        serde_json::json!({
            "kind": "publish", "request_id": "neo-bad-1", "session_id": "fabric-sess-1",
            "sender": "neoforge", "entity_id": "player-1", "expected_seq": 1,
            "op": "upsert", "payload": "hacked"
        }),
    );
    assert_eq!(unauth["status"], "rejected");
    assert!(unauth["reason"]
        .as_str()
        .unwrap()
        .contains("MirrorAuthorityViolation"));

    // Fabric updates player-1 and creates+deletes temp-item while NeoForge was at global_seq=1
    let r2 = send_rpc(
        &mut fab1_r,
        &mut fab1_w,
        serde_json::json!({
            "kind": "publish", "request_id": "g1-req-2", "session_id": "fabric-sess-1",
            "sender": "fabric", "entity_id": "player-1", "expected_seq": 1,
            "op": "upsert", "payload": "hp=15"
        }),
    );
    assert_eq!(r2["seq"], 2);
    let r3 = send_rpc(
        &mut fab1_r,
        &mut fab1_w,
        serde_json::json!({
            "kind": "publish", "request_id": "g1-req-3", "session_id": "fabric-sess-1",
            "sender": "fabric", "entity_id": "temp-item", "expected_seq": 0,
            "op": "upsert", "payload": "arrow"
        }),
    );
    assert_eq!(r3["seq"], 1);
    let r4 = send_rpc(
        &mut fab1_r,
        &mut fab1_w,
        serde_json::json!({
            "kind": "publish", "request_id": "g1-req-4", "session_id": "fabric-sess-1",
            "sender": "fabric", "entity_id": "temp-item", "expected_seq": 1,
            "op": "delete"
        }),
    );
    assert_eq!(r4["seq"], 2);

    // 5. NeoForge incremental recovery since global_seq=1
    let rec2 = send_rpc(
        &mut neo_r,
        &mut neo_w,
        serde_json::json!({"kind": "recover", "since_global_seq": 1}),
    );
    assert_eq!(rec2["items"].as_array().unwrap().len(), 3);
    assert_eq!(rec2["items"][2]["deleted"], true);

    // 6. Fabric restarts -> rotate authority session -> old session rejected
    router
        .lock()
        .unwrap()
        .rotate_authority_session("fabric-sess-2");
    let stale_fab = send_rpc(
        &mut fab1_r,
        &mut fab1_w,
        serde_json::json!({
            "kind": "publish", "request_id": "g1-stale-1", "session_id": "fabric-sess-1",
            "sender": "fabric", "entity_id": "player-1", "expected_seq": 2,
            "op": "upsert", "payload": "stale"
        }),
    );
    assert_eq!(stale_fab["status"], "rejected");
    assert!(stale_fab["reason"]
        .as_str()
        .unwrap()
        .contains("StaleAuthoritySession"));

    let fab2 = UnixStream::connect(&sock_path).unwrap();
    let mut fab2_w = fab2.try_clone().unwrap();
    let mut fab2_r = BufReader::new(fab2);
    let ok_new_sess = send_rpc(
        &mut fab2_r,
        &mut fab2_w,
        serde_json::json!({
            "kind": "publish", "request_id": "g1-new-1", "session_id": "fabric-sess-2",
            "sender": "fabric", "entity_id": "player-1", "expected_seq": 2,
            "op": "upsert", "payload": "hp=19"
        }),
    );
    assert_eq!(ok_new_sess["status"], "applied");
    assert_eq!(ok_new_sess["seq"], 3);

    // 7. Multi-entity concurrent updates without sequence corruption
    let mut handles = Vec::new();
    for ent_idx in 0..4 {
        let r = router.clone();
        handles.push(thread::spawn(move || {
            for seq in 0..10u64 {
                let res = r.lock().unwrap().apply_operation(
                    &format!("conc-{ent_idx}-{seq}"),
                    "fabric-sess-2",
                    DataBusAuthority::FabricAuthoritative,
                    &format!("entity-{ent_idx}"),
                    seq,
                    DataBusEntityOp::Upsert(format!("v={seq}")),
                );
                assert!(matches!(res, DataBusApplyResult::Applied(_)));
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    for ent_idx in 0..4 {
        assert_eq!(
            router
                .lock()
                .unwrap()
                .get_entity(&format!("entity-{ent_idx}"))
                .unwrap()
                .authoritative_seq,
            10
        );
    }

    drop(fab1_r);
    drop(fab1_w);
    drop(neo_r);
    drop(neo_w);
    drop(fab2_r);
    drop(fab2_w);
    let _ = server_handle.join();
    let _ = std::fs::remove_dir_all(&dir);
}
