package com.jvmcombiner.agent;

import java.io.BufferedReader;
import java.io.BufferedWriter;
import java.io.File;
import java.io.IOException;
import java.lang.management.GarbageCollectorMXBean;
import java.lang.management.ManagementFactory;
import java.lang.management.MemoryMXBean;
import java.lang.management.MemoryUsage;
import java.lang.management.ThreadMXBean;
import java.net.StandardProtocolFamily;
import java.net.UnixDomainSocketAddress;
import java.nio.channels.Channels;
import java.nio.channels.SocketChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.Collections;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

/**
 * J-5..J-16: Real JVM cross-loader entity & combat event loop over Java 21 UDS.
 *
 * Authority model:
 * - Fabric: authoritative player state, monster lifecycle, and damage settlement.
 * - NeoForge: read-only player/monster mirror + AttackIntent sender (never mutates local HP).
 * - Forge: strictly isolated; never publishes or settles Fabric-authoritative entities.
 */
public final class LoaderRuntimeLoop {
    private static final class AuthoritativeMonster {
        final String entityId;
        final String entityType;
        int hp;
        final int maxHp;
        long seq;

        AuthoritativeMonster(String entityId, String entityType, int hp, int maxHp, long seq) {
            this.entityId = entityId;
            this.entityType = entityType;
            this.hp = hp;
            this.maxHp = maxHp;
            this.seq = seq;
        }
    }

    private static final class MirrorMonster {
        final String entityId;
        final String entityType;
        int hp;
        final int maxHp;
        long lastSeq;

        MirrorMonster(String entityId, String entityType, int hp, int maxHp, long lastSeq) {
            this.entityId = entityId;
            this.entityType = entityType;
            this.hp = hp;
            this.maxHp = maxHp;
            this.lastSeq = lastSeq;
        }
    }

    private final String loader;
    private final String sessionId;
    private final Path busSocket;
    private final LoaderLifecycleBridge.BindingResult binding;
    private final AtomicBoolean running = new AtomicBoolean(true);
    private final AtomicLong seqGen = new AtomicLong(1);

    // Fabric authoritative state
    private final Map<String, AuthoritativeMonster> authMonsters = new ConcurrentHashMap<>();
    private final Set<String> processedAttackRequests = Collections.synchronizedSet(
        Collections.newSetFromMap(new LinkedHashMap<>(4096, 0.75f, false) {
            @Override
            protected boolean removeEldestEntry(Map.Entry<String, Boolean> eldest) {
                return size() > 4096;
            }
        })
    );

    // NeoForge mirror state
    private final Map<String, MirrorMonster> mirrorMonsters = new ConcurrentHashMap<>();
    private final Map<String, String> lastPlayerMirror = new ConcurrentHashMap<>();
    private final Map<String, String> attackOutcomes = Collections.synchronizedMap(
        new LinkedHashMap<>(4096, 0.75f, false) {
            @Override
            protected boolean removeEldestEntry(Map.Entry<String, String> eldest) {
                return size() > 4096;
            }
        }
    );
    private long mirrorLastAckedSeq = 0;

    // Stage K world lifecycle & mirror non-authority
    private final MinecraftWorldBridge worldBridge;
    private final WorldEntityLifecycle worldLifecycle = new WorldEntityLifecycle();

    // Stage N render-thread isolated visual bridge
    private final VisualRenderBridge visualBridge = new VisualRenderBridge();

    // Stage O cross-loader Create mechanical bridge
    private final MechanicalBridge mechanicalBridge = new MechanicalBridge();

    // Stage P2-1 / P2-2 persistent WAL + watermark mechanical ledger (Fabric authority)
    private PersistentMechanicalLedger p2Ledger;
    private long p2SessionKey = 0xfeedL;
    private byte[] p2HmacKeyBytes = null;
    private long neoforgeKnownAuthorityEpoch = 0L;

    public LoaderRuntimeLoop(
        String loader,
        String sessionId,
        Path busSocket,
        LoaderLifecycleBridge.BindingResult binding
    ) {
        this.loader = loader;
        this.sessionId = sessionId;
        this.busSocket = busSocket;
        this.binding = binding;
        this.worldBridge = new MinecraftWorldBridge(loader);
    }

    public void run() throws IOException {
        UnixDomainSocketAddress addr = UnixDomainSocketAddress.of(busSocket);
        try (SocketChannel channel = SocketChannel.open(StandardProtocolFamily.UNIX)) {
            channel.connect(addr);
            BufferedReader reader = new BufferedReader(
                Channels.newReader(channel, StandardCharsets.UTF_8)
            );
            BufferedWriter writer = new BufferedWriter(
                Channels.newWriter(channel, StandardCharsets.UTF_8)
            );

            Runtime.getRuntime().addShutdownHook(new Thread(() -> {
                running.set(false);
                try {
                    if (channel.isOpen()) {
                        synchronized (writer) {
                            sendLine(writer, String.format(
                                "{\"kind\":\"agent_shutdown\",\"loader\":\"%s\",\"session_id\":\"%s\",\"pid\":%d}",
                                loader, sessionId, ProcessHandle.current().pid()
                            ));
                        }
                    }
                } catch (IOException ignored) {
                }
            }, "combiner-agent-shutdown"));

            sendLine(writer, String.format(
                "{\"kind\":\"agent_handshake\",\"loader\":\"%s\",\"session_id\":\"%s\",\"pid\":%d}",
                loader, sessionId, ProcessHandle.current().pid()
            ));
            sendLine(writer, binding.toLoaderBoundJson());

            String line;
            while (running.get() && (line = reader.readLine()) != null) {
                line = line.trim();
                if (line.isEmpty()) {
                    continue;
                }
                Map<String, String> msg = parseFlatJson(line);
                String kind = msg.getOrDefault("kind", "");
                if ("cmd_shutdown".equals(kind)) {
                    sendLine(writer, String.format(
                        "{\"kind\":\"agent_shutdown\",\"loader\":\"%s\",\"session_id\":\"%s\",\"pid\":%d}",
                        loader, sessionId, ProcessHandle.current().pid()
                    ));
                    break;
                }
                handleInbound(msg, writer);
            }
        }
    }

    private void handleInbound(Map<String, String> msg, BufferedWriter writer) throws IOException {
        String kind = msg.getOrDefault("kind", "");
        switch (kind) {
            case "cmd_tick_player" -> {
                if ("fabric".equals(loader)) {
                    long seq = seqGen.getAndIncrement();
                    sendLine(writer, String.format(
                        "{\"kind\":\"player_state\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"seq\":%d,\"uuid\":\"%s\",\"x\":%s,\"y\":%s,\"z\":%s,\"yaw\":%s,\"pitch\":%s,\"sprint\":%s}",
                        sessionId,
                        seq,
                        msg.getOrDefault("uuid", "steve-001"),
                        msg.getOrDefault("x", "12.5"),
                        msg.getOrDefault("y", "64.0"),
                        msg.getOrDefault("z", "-8.25"),
                        msg.getOrDefault("yaw", "90.0"),
                        msg.getOrDefault("pitch", "0.0"),
                        msg.getOrDefault("sprint", "true")
                    ));
                }
            }
            case "cmd_spawn_monster" -> {
                if ("fabric".equals(loader)) {
                    String entityId = msg.getOrDefault("entity_id", "creeper-1");
                    String entityType = msg.getOrDefault("entity_type", "minecraft:creeper");
                    int hp = parseInt(msg.get("hp"), 20);
                    int maxHp = parseInt(msg.get("max_hp"), hp);
                    long seq = seqGen.getAndIncrement();
                    authMonsters.put(entityId, new AuthoritativeMonster(entityId, entityType, hp, maxHp, seq));
                    sendLine(writer, String.format(
                        "{\"kind\":\"monster_spawn\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"seq\":%d,\"entity_id\":\"%s\",\"entity_type\":\"%s\",\"hp\":%d,\"max_hp\":%d}",
                        sessionId, seq, entityId, entityType, hp, maxHp
                    ));
                }
            }
            case "cmd_attack" -> {
                if ("neoforge".equals(loader)) {
                    // J-11: NeoForge captures attack intent ONLY; never mutates local mirror HP.
                    String reqId = msg.getOrDefault("request_id", "atk-1");
                    String target = msg.getOrDefault("target_entity_id", "creeper-1");
                    int damage = parseInt(msg.get("damage"), 5);
                    sendLine(writer, String.format(
                        "{\"kind\":\"attack_request\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"request_id\":\"%s\",\"target_entity_id\":\"%s\",\"damage\":%d}",
                        sessionId, reqId, target, damage
                    ));
                }
            }
            case "cmd_probe_forge_authority" -> {
                if ("forge".equals(loader)) {
                    // J-16: Deliberately probe boundary; Rust DataBus must reject this.
                    sendLine(writer, String.format(
                        "{\"kind\":\"monster_spawn\",\"loader\":\"forge\",\"session_id\":\"%s\",\"seq\":999,\"entity_id\":\"forge-illegal-1\",\"entity_type\":\"minecraft:zombie\",\"hp\":20,\"max_hp\":20}",
                        sessionId
                    ));
                }
            }
            case "cmd_load_world" -> {
                String dim = msg.getOrDefault("dimension", "minecraft:overworld");
                long epoch = worldBridge.loadWorld(dim);
                sendLine(writer, String.format(
                    "{\"kind\":\"world_loaded\",\"loader\":\"%s\",\"session_id\":\"%s\",\"dimension\":\"%s\",\"world_epoch\":%d,\"mapping_probe\":\"%s\"}",
                    loader, sessionId, worldBridge.getDimension(), epoch, worldBridge.getMappingProbe()
                ));
            }
            case "cmd_world_tick" -> {
                long tick = worldBridge.tick();
                sendLine(writer, String.format(
                    "{\"kind\":\"world_tick_ack\",\"loader\":\"%s\",\"session_id\":\"%s\",\"dimension\":\"%s\",\"world_epoch\":%d,\"tick\":%d,\"mirror_count\":%d}",
                    loader, sessionId, worldBridge.getDimension(), worldBridge.getWorldEpoch(), tick, worldLifecycle.mirrorCount()
                ));
            }
            case "cmd_switch_dimension" -> {
                if ("fabric".equals(loader)) {
                    String toDim = msg.getOrDefault("dimension", "minecraft:the_nether");
                    String fromDim = worldBridge.getDimension();
                    long epoch = worldBridge.switchDimension(toDim);
                    long seq = seqGen.getAndIncrement();
                    authMonsters.clear();
                    sendLine(writer, String.format(
                        "{\"kind\":\"dimension_change\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"seq\":%d,\"from_dimension\":\"%s\",\"dimension\":\"%s\",\"world_epoch\":%d}",
                        sessionId, seq, fromDim, toDim, epoch
                    ));
                }
            }
            case "dimension_change" -> {
                if ("neoforge".equals(loader)) {
                    String toDim = msg.getOrDefault("dimension", "minecraft:the_nether");
                    long epoch = worldBridge.switchDimension(toDim);
                    int purged = worldLifecycle.purgeMirrorsOutsideDimension(toDim);
                    mirrorMonsters.clear();
                    sendLine(writer, String.format(
                        "{\"kind\":\"dimension_mirror_synced\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"dimension\":\"%s\",\"world_epoch\":%d,\"purged_mirrors\":%d,\"mirror_count\":%d}",
                        sessionId, toDim, epoch, purged, worldLifecycle.mirrorCount()
                    ));
                }
            }
            case "cmd_player_death" -> {
                if ("fabric".equals(loader)) {
                    long seq = seqGen.getAndIncrement();
                    worldLifecycle.applyPlayerDeath();
                    sendLine(writer, String.format(
                        "{\"kind\":\"player_death\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"seq\":%d,\"uuid\":\"%s\"}",
                        sessionId, seq, msg.getOrDefault("uuid", "steve-k1")
                    ));
                }
            }
            case "player_death" -> {
                if ("neoforge".equals(loader)) {
                    worldLifecycle.applyPlayerDeath();
                    sendLine(writer, String.format(
                        "{\"kind\":\"player_death_mirror_ack\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"alive\":%s,\"hp\":%d}",
                        sessionId, worldLifecycle.isPlayerAlive(), worldLifecycle.getPlayerHp()
                    ));
                }
            }
            case "cmd_player_respawn" -> {
                if ("fabric".equals(loader)) {
                    String dim = msg.getOrDefault("dimension", "minecraft:overworld");
                    int hp = parseInt(msg.get("hp"), 20);
                    long seq = seqGen.getAndIncrement();
                    worldLifecycle.applyPlayerRespawn(dim, hp);
                    sendLine(writer, String.format(
                        "{\"kind\":\"player_respawn\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"seq\":%d,\"uuid\":\"%s\",\"dimension\":\"%s\",\"hp\":%d}",
                        sessionId, seq, msg.getOrDefault("uuid", "steve-k1"), dim, hp
                    ));
                }
            }
            case "player_respawn" -> {
                if ("neoforge".equals(loader)) {
                    String dim = msg.getOrDefault("dimension", "minecraft:overworld");
                    int hp = parseInt(msg.get("hp"), 20);
                    worldLifecycle.applyPlayerRespawn(dim, hp);
                    sendLine(writer, String.format(
                        "{\"kind\":\"player_respawn_mirror_ack\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"alive\":%s,\"hp\":%d,\"dimension\":\"%s\"}",
                        sessionId, worldLifecycle.isPlayerAlive(), worldLifecycle.getPlayerHp(), worldLifecycle.getPlayerDimension()
                    ));
                }
            }
            case "cmd_unload_world" -> {
                if ("fabric".equals(loader)) {
                    long epoch = worldBridge.unloadWorld();
                    long seq = seqGen.getAndIncrement();
                    authMonsters.clear();
                    sendLine(writer, String.format(
                        "{\"kind\":\"world_unload\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"seq\":%d,\"world_epoch\":%d}",
                        sessionId, seq, epoch
                    ));
                }
            }
            case "world_unload" -> {
                if ("neoforge".equals(loader)) {
                    long epoch = worldBridge.unloadWorld();
                    int cleared = worldLifecycle.clearAllMirrors();
                    int purgedVisual = visualBridge.clearOnWorldSwitch();
                    int purgedMech = mechanicalBridge.clearMirrors();
                    mirrorMonsters.clear();
                    sendLine(writer, String.format(
                        "{\"kind\":\"world_unload_ack\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"world_epoch\":%d,\"cleared_mirrors\":%d,\"purged_visual\":%d,\"purged_mech\":%d,\"mirror_count\":%d,\"world_loaded\":%s}",
                        sessionId, epoch, cleared, purgedVisual, purgedMech, worldLifecycle.mirrorCount(), worldBridge.isWorldLoaded()
                    ));
                }
            }
            case "cmd_probe_mirror_simulation" -> {
                if ("neoforge".equals(loader)) {
                    String entityId = msg.getOrDefault("entity_id", "");
                    boolean allowed = worldLifecycle.attemptMirrorLocalSimulation(entityId);
                    WorldEntityLifecycle.MirrorEntity m = worldLifecycle.getMirror(entityId);
                    int hp = m != null ? m.hp : -1;
                    sendLine(writer, String.format(
                        "{\"kind\":\"mirror_simulation_blocked\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"entity_id\":\"%s\",\"allowed\":%s,\"blocked_count\":%d,\"hp\":%d}",
                        sessionId, entityId, allowed, worldLifecycle.getMirrorSimulationBlocked(), hp
                    ));
                }
            }
            case "cmd_visual_pose" -> {
                if ("fabric".equals(loader)) {
                    String entityId = msg.getOrDefault("entity_id", "mob-n1");
                    long ver = parseLong(msg.get("entity_version"), seqGen.getAndIncrement());
                    sendLine(writer, String.format(
                        "{\"kind\":\"visual_pose\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"entity_id\":\"%s\",\"entity_version\":%d,\"x\":%s,\"y\":%s,\"z\":%s,\"yaw\":%s,\"pitch\":%s}",
                        sessionId,
                        entityId,
                        ver,
                        msg.getOrDefault("x", "0.0"),
                        msg.getOrDefault("y", "64.0"),
                        msg.getOrDefault("z", "0.0"),
                        msg.getOrDefault("yaw", "0.0"),
                        msg.getOrDefault("pitch", "0.0")
                    ));
                }
            }
            case "visual_pose" -> {
                if ("neoforge".equals(loader)) {
                    visualBridge.enqueueFromIpc(new VisualRenderBridge.RenderCommand(
                        "visual_pose",
                        msg.getOrDefault("entity_id", ""),
                        parseDouble(msg.get("x"), 0.0),
                        parseDouble(msg.get("y"), 64.0),
                        parseDouble(msg.get("z"), 0.0),
                        (float) parseDouble(msg.get("yaw"), 0.0),
                        (float) parseDouble(msg.get("pitch"), 0.0),
                        parseLong(msg.get("entity_version"), 0L),
                        "",
                        false
                    ));
                    sendLine(writer, String.format(
                        "{\"kind\":\"visual_pose_enqueued\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"entity_id\":\"%s\"}",
                        sessionId, msg.getOrDefault("entity_id", "")
                    ));
                }
            }
            case "cmd_open_mechanical_gui" -> {
                if ("neoforge".equals(loader)) {
                    String screenId = msg.getOrDefault("screen_id", "create:mechanical_press");
                    boolean guiOpen = !"false".equalsIgnoreCase(msg.getOrDefault("gui_open", "true"));
                    visualBridge.enqueueFromIpc(new VisualRenderBridge.RenderCommand(
                        "mechanical_gui", "", 0, 0, 0, 0f, 0f, 0L, screenId, guiOpen
                    ));
                    sendLine(writer, String.format(
                        "{\"kind\":\"mechanical_gui_state\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"screen_id\":\"%s\",\"gui_open\":%s,\"read_only_to_fabric_world\":true}",
                        sessionId, screenId, guiOpen
                    ));
                }
            }
            case "cmd_drain_render_queue" -> {
                int processed = visualBridge.drainOffIpcThread();
                sendLine(writer, String.format(
                    "{\"kind\":\"render_queue_drained\",\"loader\":\"%s\",\"session_id\":\"%s\",\"processed\":%d,\"visual_mirrors\":%d,\"drift_reconciliations\":%d,\"dropped_backpressure\":%d,\"queue_depth\":%d,\"world_switch_purges\":%d,\"ipc_isolated\":%s,\"drain_thread\":\"%s\",\"gui_open\":%s,\"active_gui_screen_id\":\"%s\"}",
                    loader,
                    sessionId,
                    processed,
                    visualBridge.visualMirrorCount(),
                    visualBridge.getDriftReconciliations(),
                    visualBridge.getDroppedBackpressure(),
                    visualBridge.queueDepth(),
                    visualBridge.getWorldSwitchPurges(),
                    visualBridge.isIpcThreadIsolated(),
                    visualBridge.getLastDrainThread(),
                    visualBridge.isMechanicalGuiOpen(),
                    visualBridge.getActiveGuiScreenId()
                ));
            }
            case "cmd_saturate_render_queue" -> {
                int count = (int) parseLong(msg.get("count"), 2200L);
                for (int i = 0; i < count; i++) {
                    visualBridge.enqueueFromIpc(new VisualRenderBridge.RenderCommand(
                        "visual_pose",
                        "sat-" + (i % 16),
                        i * 0.1,
                        64.0,
                        0.0,
                        0f,
                        0f,
                        i + 1L,
                        "",
                        false
                    ));
                }
                sendLine(writer, String.format(
                    "{\"kind\":\"render_queue_saturated\",\"loader\":\"%s\",\"session_id\":\"%s\",\"enqueued\":%d,\"queue_depth\":%d,\"dropped_backpressure\":%d}",
                    loader,
                    sessionId,
                    count,
                    visualBridge.queueDepth(),
                    visualBridge.getDroppedBackpressure()
                ));
            }
            case "cmd_clear_visual_world" -> {
                int cleared = visualBridge.clearOnWorldSwitch();
                sendLine(writer, String.format(
                    "{\"kind\":\"visual_world_cleared\",\"loader\":\"%s\",\"session_id\":\"%s\",\"cleared\":%d,\"queue_depth\":%d,\"visual_mirrors\":%d,\"world_switch_purges\":%d}",
                    loader,
                    sessionId,
                    cleared,
                    visualBridge.queueDepth(),
                    visualBridge.visualMirrorCount(),
                    visualBridge.getWorldSwitchPurges()
                ));
            }
            case "cmd_ping" -> {
                sendLine(writer, String.format(
                    "{\"kind\":\"pong\",\"loader\":\"%s\",\"session_id\":\"%s\",\"pid\":%d,\"mirror_count\":%d,\"auth_count\":%d,\"last_acked_seq\":%d}",
                    loader, sessionId, ProcessHandle.current().pid(), mirrorMonsters.size(), authMonsters.size(), mirrorLastAckedSeq
                ));
            }
            case "cmd_remove_monster" -> {
                if ("fabric".equals(loader)) {
                    String entityId = msg.getOrDefault("entity_id", "");
                    authMonsters.remove(entityId);
                    long seq = seqGen.getAndIncrement();
                    sendLine(writer, String.format(
                        "{\"kind\":\"monster_remove\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"seq\":%d,\"entity_id\":\"%s\"}",
                        sessionId, seq, entityId
                    ));
                }
            }
            case "cmd_runtime_metrics" -> {
                MemoryMXBean mem = ManagementFactory.getMemoryMXBean();
                MemoryUsage heap = mem.getHeapMemoryUsage();
                MemoryUsage nonHeap = mem.getNonHeapMemoryUsage();
                long gcCount = 0;
                long gcTimeMs = 0;
                for (GarbageCollectorMXBean gc : ManagementFactory.getGarbageCollectorMXBeans()) {
                    long c = gc.getCollectionCount();
                    if (c > 0) gcCount += c;
                    long t = gc.getCollectionTime();
                    if (t > 0) gcTimeMs += t;
                }
                ThreadMXBean threads = ManagementFactory.getThreadMXBean();
                int openFdCount = countOpenFds();
                sendLine(writer, String.format(
                    "{\"kind\":\"runtime_metrics\",\"loader\":\"%s\",\"session_id\":\"%s\",\"pid\":%d,\"heap_used_kb\":%d,\"heap_committed_kb\":%d,\"non_heap_used_kb\":%d,\"gc_count\":%d,\"gc_time_ms\":%d,\"thread_count\":%d,\"open_fd_count\":%d,\"auth_count\":%d,\"mirror_count\":%d,\"world_loaded\":%s}",
                    loader,
                    sessionId,
                    ProcessHandle.current().pid(),
                    Math.max(0L, heap.getUsed() / 1024L),
                    Math.max(0L, heap.getCommitted() / 1024L),
                    Math.max(0L, nonHeap.getUsed() / 1024L),
                    gcCount,
                    gcTimeMs,
                    threads.getThreadCount(),
                    openFdCount,
                    authMonsters.size(),
                    mirrorMonsters.size(),
                    worldBridge.isWorldLoaded()
                ));
            }
            case "attack_request" -> {
                if ("fabric".equals(loader)) {
                    settleAuthoritativeAttack(msg, writer);
                }
            }
            case "player_state" -> {
                if ("neoforge".equals(loader)) {
                    lastPlayerMirror.put("uuid", msg.getOrDefault("uuid", ""));
                    lastPlayerMirror.put("x", msg.getOrDefault("x", "0"));
                    lastPlayerMirror.put("y", msg.getOrDefault("y", "0"));
                    lastPlayerMirror.put("z", msg.getOrDefault("z", "0"));
                    sendLine(writer, String.format(
                        "{\"kind\":\"player_mirror_applied\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"uuid\":\"%s\",\"seq\":%s}",
                        sessionId, msg.getOrDefault("uuid", ""), msg.getOrDefault("seq", "0")
                    ));
                }
            }
            case "monster_spawn", "monster_update" -> {
                if ("neoforge".equals(loader)) {
                    String entityId = msg.getOrDefault("entity_id", "");
                    String entityType = msg.getOrDefault("entity_type", "minecraft:creeper");
                    String dim = msg.getOrDefault("dimension", worldBridge.getDimension());
                    int hp = parseInt(msg.get("hp"), 0);
                    int maxHp = parseInt(msg.get("max_hp"), hp);
                    long seq = parseLong(msg.get("seq"), 0L);
                    mirrorMonsters.put(entityId, new MirrorMonster(entityId, entityType, hp, maxHp, seq));
                    worldLifecycle.applyMirrorSpawnOrUpdate(entityId, entityType, dim, hp, maxHp, seq);
                    mirrorLastAckedSeq = Math.max(mirrorLastAckedSeq, seq);
                    sendLine(writer, String.format(
                        "{\"kind\":\"entity_ack\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"entity_id\":\"%s\",\"seq\":%d,\"hp\":%d}",
                        sessionId, entityId, seq, hp
                    ));
                }
            }
            case "monster_remove" -> {
                if ("neoforge".equals(loader)) {
                    String entityId = msg.getOrDefault("entity_id", "");
                    long seq = parseLong(msg.get("seq"), 0L);
                    mirrorMonsters.remove(entityId);
                    worldLifecycle.removeMirror(entityId);
                    mirrorLastAckedSeq = Math.max(mirrorLastAckedSeq, seq);
                    sendLine(writer, String.format(
                        "{\"kind\":\"entity_ack\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"entity_id\":\"%s\",\"seq\":%d,\"removed\":true}",
                        sessionId, entityId, seq
                    ));
                }
            }
            case "attack_confirm" -> {
                if ("neoforge".equals(loader)) {
                    String reqId = msg.getOrDefault("request_id", "");
                    String status = msg.getOrDefault("status", "");
                    attackOutcomes.put(reqId, status);
                    sendLine(writer, String.format(
                        "{\"kind\":\"attack_outcome_recorded\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"request_id\":\"%s\",\"status\":\"%s\",\"remaining_hp\":%s}",
                        sessionId, reqId, status, msg.getOrDefault("remaining_hp", "0")
                    ));
                }
            }
            case "authority_rejected" -> {
                // Expected for Forge isolation probe or stale session
                sendLine(writer, String.format(
                    "{\"kind\":\"rejection_observed\",\"loader\":\"%s\",\"reason\":\"%s\"}",
                    loader, msg.getOrDefault("reason", "unknown")
                ));
            }
            case "cmd_mech_upsert" -> {
                if ("fabric".equals(loader)) {
                    String entityId = msg.getOrDefault("entity_id", "press-1");
                    String blockId = msg.getOrDefault("block_id", "create:mechanical_press");
                    double rpm = parseDouble(msg.get("rpm"), 32.0);
                    double angle = parseDouble(msg.get("angle_deg"), 0.0);
                    int su = parseInt(msg.get("stress_units"), 256);
                    int cap = parseInt(msg.get("stress_capacity"), 512);
                    double progress = parseDouble(msg.get("progress"), 0.0);
                    boolean powered = !"false".equalsIgnoreCase(msg.getOrDefault("powered", "true"));
                    String recipe = msg.getOrDefault("recipe_id", "minecraft:iron_ingot");
                    long ver = parseLong(msg.get("state_version"), 1L);
                    MechanicalBridge.MechanicalState st = mechanicalBridge.upsertAuthoritative(
                        entityId, blockId, rpm, angle, su, cap, progress, powered, recipe, worldBridge.getWorldEpoch(), ver
                    );
                    sendLine(writer, String.format(
                        "{\"kind\":\"mech_state_sync\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"entity_id\":\"%s\",\"block_id\":\"%s\",\"rpm\":%.2f,\"angle_deg\":%.2f,\"stress_units\":%d,\"stress_capacity\":%d,\"progress\":%.2f,\"powered\":%s,\"recipe_id\":\"%s\",\"world_epoch\":%d,\"state_version\":%d}",
                        sessionId, st.entityId, st.blockId, st.rpm, st.angleDeg, st.stressUnits, st.stressCapacity, st.progress, st.powered, st.recipeId, st.worldEpoch, st.stateVersion
                    ));
                }
            }
            case "mech_state_sync" -> {
                if ("neoforge".equals(loader)) {
                    String entityId = msg.getOrDefault("entity_id", "");
                    MechanicalBridge.MechanicalState mirror = new MechanicalBridge.MechanicalState(
                        entityId,
                        msg.getOrDefault("block_id", "create:mechanical_press"),
                        parseDouble(msg.get("rpm"), 0.0),
                        parseDouble(msg.get("angle_deg"), 0.0),
                        parseInt(msg.get("stress_units"), 0),
                        parseInt(msg.get("stress_capacity"), 0),
                        parseDouble(msg.get("progress"), 0.0),
                        !"false".equalsIgnoreCase(msg.getOrDefault("powered", "true")),
                        msg.getOrDefault("recipe_id", ""),
                        parseLong(msg.get("world_epoch"), 1L),
                        parseLong(msg.get("state_version"), 1L)
                    );
                    mechanicalBridge.applyMirror(mirror);
                    sendLine(writer, String.format(
                        "{\"kind\":\"mech_mirror_ack\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"entity_id\":\"%s\",\"mirror_count\":%d,\"state_version\":%d}",
                        sessionId, entityId, mechanicalBridge.mirrorCount(), mirror.stateVersion
                    ));
                }
            }
            case "cmd_mech_interact" -> {
                if ("neoforge".equals(loader)) {
                    sendLine(writer, String.format(
                        "{\"kind\":\"mech_interact_request\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"request_id\":\"%s\",\"target_entity_id\":\"%s\",\"action\":\"%s\",\"expected_state_version\":%s}",
                        sessionId,
                        msg.getOrDefault("request_id", "mech-req-1"),
                        msg.getOrDefault("target_entity_id", "press-1"),
                        msg.getOrDefault("action", "trigger_press"),
                        msg.getOrDefault("expected_state_version", "1")
                    ));
                }
            }
            case "mech_interact_request" -> {
                if ("fabric".equals(loader)) {
                    String reqId = msg.getOrDefault("request_id", "");
                    String sourceLoader = msg.getOrDefault("loader", "unknown");
                    String targetId = msg.getOrDefault("target_entity_id", "");
                    String action = msg.getOrDefault("action", "trigger_press");
                    long expectedVer = parseLong(msg.get("expected_state_version"), 0L);
                    MechanicalBridge.InteractionResult res = mechanicalBridge.settleInteraction(
                        reqId, sourceLoader, targetId, action, expectedVer
                    );
                    sendLine(writer, String.format(
                        "{\"kind\":\"mech_interact_confirm\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"request_id\":\"%s\",\"target_entity_id\":\"%s\",\"status\":\"%s\",\"new_state_version\":%d,\"progress\":%.2f}",
                        sessionId, reqId, targetId, res.status, res.newStateVersion, res.progress
                    ));
                }
            }
            case "mech_interact_confirm" -> {
                if ("neoforge".equals(loader)) {
                    sendLine(writer, String.format(
                        "{\"kind\":\"mech_interact_ack\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"request_id\":\"%s\",\"status\":\"%s\",\"new_state_version\":%s}",
                        sessionId,
                        msg.getOrDefault("request_id", ""),
                        msg.getOrDefault("status", ""),
                        msg.getOrDefault("new_state_version", "0")
                    ));
                }
            }
            case "cmd_forge_mech_probe" -> {
                if ("forge".equals(loader)) {
                    sendLine(writer, String.format(
                        "{\"kind\":\"mech_state_sync\",\"loader\":\"forge\",\"session_id\":\"%s\",\"entity_id\":\"forge-illegal-press\",\"block_id\":\"create:mechanical_press\",\"state_version\":99}",
                        sessionId
                    ));
                }
            }
            case "cmd_p2_open_ledger" -> {
                if ("fabric".equals(loader)) {
                    String dir = msg.getOrDefault("ledger_dir", "/tmp/p2_ledger");
                    int cap = parseInt(msg.get("capacity"), 4);
                    long defWorld = parseLong(msg.get("world_epoch"), 1L);
                    boolean bump = "true".equalsIgnoreCase(msg.getOrDefault("bump_authority_epoch", "false"));
                    String crashStage = msg.getOrDefault("inject_crash_stage", "");
                    p2SessionKey = parseLong(msg.get("session_key"), 0xfeedL);
                    if (p2Ledger != null) {
                        try { p2Ledger.close(); } catch (IOException ignored) {}
                        p2Ledger = null;
                    }
                    try {
                        p2Ledger = PersistentMechanicalLedger.openAndRecover(Path.of(dir), cap, defWorld, bump, crashStage);
                        sendLine(writer, String.format(
                            "{\"kind\":\"p2_ledger_ready\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"indeterminate_count\":%d,\"neoforge_watermark\":%d,\"raw_payload_index_size\":%d,\"index_consistent\":%s,\"auth_mode\":\"%s\"}",
                            sessionId, p2Ledger.getAuthorityEpoch(), p2Ledger.getIndeterminateCount(), p2Ledger.getWatermark("neoforge"), p2Ledger.getRawPayloadIndexSize(), p2Ledger.verifyIndexWatermarkConsistency(), MechanicalCommand.AUTH_MODE_LABEL
                        ));
                    } catch (PersistentMechanicalLedger.LedgerCorruptionException e) {
                        p2Ledger = null;
                        sendLine(writer, String.format(
                            "{\"kind\":\"p2_ledger_corrupted\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"error\":\"%s\"}",
                            sessionId, e.getMessage().replace("\"", "'")
                        ));
                    } catch (IOException ioe) {
                        p2Ledger = null;
                        sendLine(writer, String.format(
                            "{\"kind\":\"p2_ledger_recovery_io_error\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"error\":\"%s\"}",
                            sessionId, ioe.getMessage().replace("\"", "'")
                        ));
                    }
                }
            }
            case "cmd_p2_register_node" -> {
                if ("fabric".equals(loader) && p2Ledger != null) {
                    PersistentMechanicalLedger.NodeState ns = new PersistentMechanicalLedger.NodeState(
                        msg.getOrDefault("structure_id", "contraption-p2"),
                        parseLong(msg.get("structure_version"), 1L),
                        msg.getOrDefault("entity_id", "press-1"),
                        parseLong(msg.get("node_version"), 1L),
                        parseInt(msg.get("progress_pct"), 0),
                        parseInt(msg.get("rpm"), 32),
                        !"false".equalsIgnoreCase(msg.getOrDefault("powered", "true")),
                        msg.getOrDefault("recipe_id", "minecraft:iron_ingot"),
                        parseInt(msg.get("capacity_su"), 1024),
                        parseInt(msg.get("impact_per_rpm"), 4)
                    );
                    p2Ledger.registerNode(ns);
                    sendLine(writer, String.format(
                        "{\"kind\":\"p2_node_registered\",\"loader\":\"fabric\",\"entity_id\":\"%s\",\"node_version\":%d}",
                        ns.entityId, ns.nodeVersion
                    ));
                }
            }
            case "cmd_p2_exec" -> {
                if ("fabric".equals(loader)) {
                    if (p2Ledger == null) {
                        sendLine(writer, "{\"kind\":\"p2_exec_result\",\"status\":\"LedgerUnavailableCorrupted\",\"replayed\":false}");
                    } else {
                        MechanicalCommand cmd = MechanicalCommand.fromMap(msg);
                        long nowMs = parseLong(msg.get("now_ms"), 1000L);
                        String crashStage = msg.getOrDefault("inject_crash_stage", "");
                        PersistentMechanicalLedger.ExecResponse resp = p2Ledger.execute(cmd, sessionId, p2SessionKey, nowMs, crashStage);
                        int eff = p2Ledger.getEffectCount(cmd.transactionId);
                        sendLine(writer, String.format(
                            "{\"kind\":\"p2_exec_result\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"transaction_id\":\"%s\",\"status\":\"%s\",\"replayed\":%s,\"structure_version\":%d,\"node_version\":%d,\"progress_pct\":%d,\"rpm\":%d,\"watermark\":%d,\"authority_epoch\":%d,\"effect_count\":%d,\"auth_mode\":\"%s\"}",
                            sessionId, cmd.transactionId, resp.status, resp.replayed, resp.structureVersion, resp.nodeVersion,
                            resp.progressPct, resp.rpm, resp.watermark, resp.authorityEpoch, eff, MechanicalCommand.AUTH_MODE_LABEL
                        ));
                    }
                }
            }
            case "cmd_p2_query" -> {
                if ("fabric".equals(loader) && p2Ledger != null) {
                    String cl = msg.getOrDefault("client_loader", "neoforge");
                    long seq = parseLong(msg.get("client_seq"), 0L);
                    PersistentMechanicalLedger.ExecResponse resp = p2Ledger.query(cl, seq);
                    sendLine(writer, String.format(
                        "{\"kind\":\"p2_query_result\",\"loader\":\"fabric\",\"client_loader\":\"%s\",\"client_seq\":%d,\"status\":\"%s\",\"replayed\":%s,\"node_version\":%d,\"progress_pct\":%d,\"watermark\":%d,\"authority_epoch\":%d}",
                        cl, seq, resp.status, resp.replayed, resp.nodeVersion, resp.progressPct, resp.watermark, resp.authorityEpoch
                    ));
                }
            }
            case "cmd_p2_set_hmac_key" -> {
                if ("fabric".equals(loader)) {
                    byte[] decoded = MechanicalCommand.hexToBytes(msg.getOrDefault("hmac_key_hex", ""));
                    this.p2HmacKeyBytes = decoded;
                    sendLine(writer, String.format(
                        "{\"kind\":\"p2_hmac_key_installed\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"key_bytes\":%d,\"auth_mode\":\"%s\"}",
                        sessionId, decoded != null ? decoded.length : 0, MechanicalCommand.HMAC_AUTH_MODE_LABEL
                    ));
                }
            }
            case "cmd_p2_exec_hmac" -> {
                if ("fabric".equals(loader)) {
                    if (p2Ledger == null) {
                        sendLine(writer, "{\"kind\":\"p2_exec_result\",\"status\":\"LedgerUnavailableCorrupted\",\"replayed\":false}");
                    } else {
                        MechanicalCommand cmd = MechanicalCommand.fromMap(msg);
                        long nowMs = parseLong(msg.get("now_ms"), 1000L);
                        String crashStage = msg.getOrDefault("inject_crash_stage", "");
                        try {
                            PersistentMechanicalLedger.ExecResponse resp = p2Ledger.executeWithHmac(cmd, sessionId, p2HmacKeyBytes, nowMs, crashStage);
                            int eff = p2Ledger.getEffectCount(cmd.transactionId);
                            sendLine(writer, String.format(
                                "{\"kind\":\"p2_exec_result\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"transaction_id\":\"%s\",\"status\":\"%s\",\"replayed\":%s,\"structure_version\":%d,\"node_version\":%d,\"progress_pct\":%d,\"rpm\":%d,\"watermark\":%d,\"authority_epoch\":%d,\"effect_count\":%d,\"auth_mode\":\"%s\"}",
                                sessionId, cmd.transactionId, resp.status, resp.replayed, resp.structureVersion, resp.nodeVersion,
                                resp.progressPct, resp.rpm, resp.watermark, resp.authorityEpoch, eff, MechanicalCommand.HMAC_AUTH_MODE_LABEL
                            ));
                        } catch (IOException ioe) {
                            sendLine(writer, String.format(
                                "{\"kind\":\"p2_exec_io_error\",\"loader\":\"fabric\",\"transaction_id\":\"%s\",\"error\":\"%s\"}",
                                cmd.transactionId, ioe.getMessage().replace("\"", "'")
                            ));
                        }
                    }
                }
            }
            case "cmd_p2_checkpoint_compact" -> {
                if ("fabric".equals(loader) && p2Ledger != null) {
                    String crashStage = msg.getOrDefault("inject_crash_stage", "");
                    try {
                        p2Ledger.createCheckpointAndCompact(crashStage);
                        sendLine(writer, String.format(
                            "{\"kind\":\"p2_checkpoint_ok\",\"loader\":\"fabric\",\"checkpoint_count\":%d,\"wal_compaction_count\":%d,\"neoforge_watermark\":%d,\"authority_epoch\":%d,\"raw_payload_index_size\":%d,\"index_consistent\":%s}",
                            p2Ledger.getCheckpointCount(), p2Ledger.getWalCompactionCount(), p2Ledger.getWatermark("neoforge"), p2Ledger.getAuthorityEpoch(), p2Ledger.getRawPayloadIndexSize(), p2Ledger.verifyIndexWatermarkConsistency()
                        ));
                    } catch (IOException ioe) {
                        sendLine(writer, String.format(
                            "{\"kind\":\"p2_checkpoint_io_error\",\"loader\":\"fabric\",\"error\":\"%s\"}",
                            ioe.getMessage().replace("\"", "'")
                        ));
                    }
                }
            }
            case "cmd_p2_neoforge_mirror_epoch" -> {
                if ("neoforge".equals(loader)) {
                    long incomingEpoch = parseLong(msg.get("authority_epoch"), 0L);
                    long nodeVersion = parseLong(msg.get("node_version"), 0L);
                    if (incomingEpoch < neoforgeKnownAuthorityEpoch) {
                        sendLine(writer, String.format(
                            "{\"kind\":\"p2_neoforge_stale_epoch_rejected\",\"loader\":\"neoforge\",\"incoming_epoch\":%d,\"known_epoch\":%d,\"node_version\":%d}",
                            incomingEpoch, neoforgeKnownAuthorityEpoch, nodeVersion
                        ));
                    } else {
                        neoforgeKnownAuthorityEpoch = incomingEpoch;
                        sendLine(writer, String.format(
                            "{\"kind\":\"p2_neoforge_epoch_accepted\",\"loader\":\"neoforge\",\"known_epoch\":%d,\"node_version\":%d}",
                            neoforgeKnownAuthorityEpoch, nodeVersion
                        ));
                    }
                }
            }
            case "cmd_p2_set_disk_full" -> {
                if ("fabric".equals(loader) && p2Ledger != null) {
                    boolean full = "true".equalsIgnoreCase(msg.getOrDefault("enabled", "false"));
                    p2Ledger.setSimulateDiskFull(full);
                    sendLine(writer, String.format(
                        "{\"kind\":\"p2_disk_full_mode\",\"loader\":\"fabric\",\"enabled\":%s}",
                        full
                    ));
                }
            }
            default -> {
                // Ignore unrecognized control messages safely
            }
        }
    }

    private void settleAuthoritativeAttack(Map<String, String> msg, BufferedWriter writer) throws IOException {
        String reqId = msg.getOrDefault("request_id", "");
        String reqSession = msg.getOrDefault("session_id", "");
        String target = msg.getOrDefault("target_entity_id", "");
        int damage = parseInt(msg.get("damage"), 0);

        if (!sessionId.equals(reqSession)) {
            sendLine(writer, String.format(
                "{\"kind\":\"attack_confirm\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"request_id\":\"%s\",\"target_entity_id\":\"%s\",\"status\":\"RejectedStaleSession\",\"remaining_hp\":0}",
                sessionId, reqId, target
            ));
            return;
        }
        if (processedAttackRequests.contains(reqId)) {
            AuthoritativeMonster existing = authMonsters.get(target);
            int hp = existing != null ? existing.hp : 0;
            sendLine(writer, String.format(
                "{\"kind\":\"attack_confirm\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"request_id\":\"%s\",\"target_entity_id\":\"%s\",\"status\":\"DuplicateIgnored\",\"remaining_hp\":%d}",
                sessionId, reqId, target, hp
            ));
            return;
        }
        AuthoritativeMonster mob = authMonsters.get(target);
        if (mob == null) {
            sendLine(writer, String.format(
                "{\"kind\":\"attack_confirm\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"request_id\":\"%s\",\"target_entity_id\":\"%s\",\"status\":\"TargetNotFound\",\"remaining_hp\":0}",
                sessionId, reqId, target
            ));
            return;
        }
        processedAttackRequests.add(reqId);
        mob.hp = Math.max(0, mob.hp - Math.max(0, damage));
        long seq = seqGen.getAndIncrement();
        mob.seq = seq;

        sendLine(writer, String.format(
            "{\"kind\":\"attack_confirm\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"request_id\":\"%s\",\"target_entity_id\":\"%s\",\"status\":\"Applied\",\"remaining_hp\":%d}",
            sessionId, reqId, target, mob.hp
        ));
        if (mob.hp == 0) {
            authMonsters.remove(target);
            sendLine(writer, String.format(
                "{\"kind\":\"monster_remove\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"seq\":%d,\"entity_id\":\"%s\"}",
                sessionId, seq, target
            ));
        } else {
            sendLine(writer, String.format(
                "{\"kind\":\"monster_update\",\"loader\":\"fabric\",\"session_id\":\"%s\",\"seq\":%d,\"entity_id\":\"%s\",\"entity_type\":\"%s\",\"hp\":%d,\"max_hp\":%d}",
                sessionId, seq, target, mob.entityType, mob.hp, mob.maxHp
            ));
        }
    }

    private static void sendLine(BufferedWriter writer, String json) throws IOException {
        writer.write(json);
        writer.newLine();
        writer.flush();
    }

    static Map<String, String> parseFlatJson(String json) {
        Map<String, String> out = new HashMap<>();
        String trimmed = json.trim();
        if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
            trimmed = trimmed.substring(1, trimmed.length() - 1);
        }
        int i = 0;
        int n = trimmed.length();
        while (i < n) {
            while (i < n && (trimmed.charAt(i) == ' ' || trimmed.charAt(i) == ',')) {
                i++;
            }
            if (i >= n || trimmed.charAt(i) != '"') {
                break;
            }
            int kStart = ++i;
            while (i < n && trimmed.charAt(i) != '"') {
                i++;
            }
            String key = trimmed.substring(kStart, i);
            i++; // skip closing quote
            while (i < n && (trimmed.charAt(i) == ' ' || trimmed.charAt(i) == ':')) {
                i++;
            }
            if (i < n && trimmed.charAt(i) == '"') {
                int vStart = ++i;
                while (i < n && trimmed.charAt(i) != '"') {
                    i++;
                }
                out.put(key, trimmed.substring(vStart, i));
                i++;
            } else {
                int vStart = i;
                while (i < n && trimmed.charAt(i) != ',' && trimmed.charAt(i) != '}') {
                    i++;
                }
                out.put(key, trimmed.substring(vStart, i).trim());
            }
        }
        return out;
    }

    private static int parseInt(String s, int fallback) {
        if (s == null || s.isEmpty()) {
            return fallback;
        }
        try {
            return Integer.parseInt(s);
        } catch (NumberFormatException e) {
            return fallback;
        }
    }

    private static long parseLong(String s, long fallback) {
        if (s == null || s.isEmpty()) {
            return fallback;
        }
        try {
            return Long.parseLong(s);
        } catch (NumberFormatException e) {
            return fallback;
        }
    }

    private static double parseDouble(String s, double fallback) {
        if (s == null || s.isEmpty()) {
            return fallback;
        }
        try {
            return Double.parseDouble(s);
        } catch (NumberFormatException e) {
            return fallback;
        }
    }

    private static int countOpenFds() {
        File devFd = new File("/dev/fd");
        String[] list = devFd.list();
        return list != null ? list.length : -1;
    }
}
