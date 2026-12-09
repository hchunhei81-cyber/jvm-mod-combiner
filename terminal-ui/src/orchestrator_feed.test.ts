import assert from "node:assert/strict";
import test from "node:test";
import {
  OrchestratorEventTracker,
  validateOrchestratorSnapshot,
} from "./orchestrator_feed.js";

function validRaw(seq: number, extra: Record<string, unknown> = {}) {
  return {
    session_id: "orch-session-1",
    state_version: seq,
    seq,
    timestamp_ms: 1000 * seq,
    stale: false,
    history_incomplete: false,
    session_reset_detected: false,
    mutation_gate_enabled: false,
    transaction_ready: false,
    ax_executor_enabled: false,
    window_count: 2,
    topology_valid: true,
    display_count: 1,
    recovery: {
      overlay_status: "active",
      consistency: "consistent_read_only",
      requires_repreflight: false,
    },
    recent_event_count: 1,
    dropped_events: 0,
    ...extra,
  };
}

test("C-3 rejects snapshot with mutation_gate_enabled=true", () => {
  assert.throws(
    () =>
      validateOrchestratorSnapshot(
        validRaw(1, { mutation_gate_enabled: true }),
      ),
    /Safety invariant violated/,
  );
});

test("C-3 tracks sequence gaps, dropped events, and fault history", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.ingestSnapshot(
    validRaw(5, {
      stale: true,
      recovery: {
        overlay_status: "exited_unexpectedly",
        consistency: "overlay_exited_windows_untouched",
        requires_repreflight: true,
      },
    }),
  );

  const state = tracker.getState();
  assert.equal(state.connection, "connected");
  assert.equal(state.lastSeq, 5);
  assert.equal(state.totalDroppedEvents, 3);
  assert.equal(state.stale, true);
  assert.equal(state.faultHistory.length, 2);
});

test("C-3 transitions disconnected -> reconnecting -> connected cleanly", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.markDisconnected("UDS EOF", 2000);
  assert.equal(tracker.getState().connection, "disconnected");
  assert.equal(tracker.getState().stale, true);

  assert.equal(tracker.markReconnecting(), 1);
  assert.equal(tracker.getState().connection, "reconnecting");

  tracker.ingestSnapshot(validRaw(2));
  assert.equal(tracker.getState().connection, "connected");
  assert.equal(tracker.getState().reconnectAttempts, 0);
});

test("D-3 rejects missing or wrong-type safety flags and event version mismatch", () => {
  const missingFlag = validRaw(1);
  delete (missingFlag as Record<string, unknown>).mutation_gate_enabled;
  assert.throws(() => validateOrchestratorSnapshot(missingFlag), /Safety invariant/);

  assert.throws(
    () => validateOrchestratorSnapshot(validRaw(1, { ax_executor_enabled: "false" })),
    /Safety invariant/,
  );

  assert.throws(
    () =>
      validateOrchestratorSnapshot(
        validRaw(2, {
          state_version: 2,
          recent_events: [{ seq: 2, state_version: 99, timestamp_ms: 2000 }],
        }),
      ),
    /consistency violated/,
  );
});

test("D-3 detects session reset on reconnect, stateVersion regression, stale expiry, and fault overflow", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1, { session_id: "s1", state_version: 2 }));
  assert.equal(tracker.isDataFresh(1500, 1000), true);
  assert.equal(tracker.isDataFresh(5000, 1000), false);

  assert.throws(
    () => tracker.ingestSnapshot(validRaw(2, { session_id: "s1", state_version: 1 })),
    /State version regression/,
  );

  // Reconnect into a new orchestrator session
  tracker.markDisconnected("kernel restarted", 2000);
  assert.equal(tracker.isDataFresh(2001, 5000), false);
  tracker.ingestSnapshot(validRaw(1, { session_id: "s2", state_version: 1 }));
  assert.equal(tracker.getState().hasEventGap, true);
  assert.equal(tracker.getState().sessionId, "s2");

  // Overflow the 64-entry fault ring buffer and verify droppedFaultCount is preserved
  for (let i = 0; i < 70; i++) {
    tracker.markDisconnected(`drop-${i}`, 3000 + i);
  }
  const finalState = tracker.getState();
  assert.equal(finalState.faultHistory.length, 64);
  assert.ok(finalState.droppedFaultCount >= 6);
  assert.ok(finalState.totalFaultCount >= 70);
});

test("E-3 tracks latency, event throughput, and rebuilds state cleanly after gap", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1, { recent_event_count: 2 }), 1012);
  tracker.ingestSnapshot(
    validRaw(4, { timestamp_ms: 3000, recent_event_count: 3 }),
    3025,
  );
  assert.equal(tracker.getState().hasEventGap, true);
  assert.equal(tracker.getState().lastIngestLatencyMs, 25);
  assert.equal(tracker.getState().maxIngestLatencyMs, 25);
  assert.ok(tracker.getState().eventsPerSec > 0);

  tracker.rebuildFromSnapshot(
    validRaw(1, {
      session_id: "s-rebuilt",
      state_version: 1,
      timestamp_ms: 4000,
      recent_event_count: 1,
    }),
    4010,
  );
  const s = tracker.getState();
  assert.equal(s.hasEventGap, false);
  assert.equal(s.rebuildCount, 1);
  assert.equal(s.sessionId, "s-rebuilt");
  assert.ok(s.faultHistory.length >= 2);
});

test("F-6 handles 2000-snapshot throughput, fault history queries, and observability summary", () => {
  const tracker = new OrchestratorEventTracker();
  for (let i = 1; i <= 2000; i++) {
    tracker.ingestSnapshot(
      validRaw(i, {
        timestamp_ms: 1000 + i * 10,
        recent_event_count: 2,
        recovery:
          i % 500 === 0
            ? {
                overlay_status: "exited_unexpectedly",
                consistency: "overlay_exited_windows_untouched",
                requires_repreflight: true,
              }
            : {
                overlay_status: "active",
                consistency: "consistent_read_only",
                requires_repreflight: false,
              },
      }),
      1005 + i * 10,
    );
  }
  const swiftFaults = tracker.queryFaults({ subsystem: "swift", sinceSeq: 1000, limit: 2 });
  assert.equal(swiftFaults.length, 2);
  const summary = tracker.getObservabilitySummary();
  assert.equal(summary.totalIngestedSnapshots, 2000);
  assert.equal(summary.totalIngestedEvents, 4000);
  assert.ok(summary.eventsPerSec > 100);
  assert.equal(summary.maxIngestLatencyMs, 5);
  assert.equal(summary.p50_ingest_latency_ms, 5);
  assert.equal(summary.p95_ingest_latency_ms, 5);
  assert.equal(summary.p99_ingest_latency_ms, 5);

  const dash = tracker.getUnifiedRuntimeDashboard("blocked_missing_java21");
  assert.equal(dash.verificationTier, "blocked_missing_java21");
  assert.equal(dash.databus.connection, "connected");
  assert.equal(dash.safety.mutationGateEnabled, false);
  assert.equal(dash.safety.transactionReady, false);
  assert.equal(dash.safety.axExecutorEnabled, false);
});

test("J-17: loader runtime monitor enforces runtime_verified gate", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    fabricBound: true,
    neoforgeBound: true,
    forgeBound: true,
    playerSyncCount: 2,
    monsterSyncCount: 3,
    attackConfirmedCount: 1,
    duplicateAttacksIgnored: 1,
    forgeIsolationRejections: 1,
    recoveryResyncCount: 1,
    soakWallSecs: 10, // < 1800s -> must NOT claim runtime_verified yet
  });

  const beforeSoak = tracker.getUnifiedRuntimeDashboard("runtime_verified");
  assert.equal(beforeSoak.verificationTier, "process_verified");
  assert.equal(beforeSoak.loaderMonitor.crossJvmLoopReady, true);
  assert.equal(beforeSoak.loaderMonitor.runtimeVerifiedEligible, false);

  tracker.recordLoaderTelemetry({ soakWallSecs: 1800 });
  const afterSoak = tracker.getUnifiedRuntimeDashboard("runtime_verified");
  assert.equal(afterSoak.verificationTier, "runtime_verified");
  assert.equal(afterSoak.loaderMonitor.runtimeVerifiedEligible, true);
});

test("K-17: world runtime monitor tracks dimension switch, death, respawn, unload, and mirror block", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    fabricBound: true,
    neoforgeBound: true,
    forgeBound: true,
    playerSyncCount: 1,
    monsterSyncCount: 2,
    attackConfirmedCount: 2,
    duplicateAttacksIgnored: 1,
    forgeIsolationRejections: 1,
    recoveryResyncCount: 1,
    worldLoaded: true,
    dimension: "minecraft:the_nether",
    worldEpoch: 2,
    worldTicks: 20,
    dimensionSwitches: 1,
    entityDeathRemovals: 1,
    playerRespawns: 1,
    worldUnloads: 1,
    mirrorSimBlockedCount: 1,
    soakWallSecs: 5,
  });

  const monitor = tracker.getLoaderRuntimeMonitor();
  assert.equal(monitor.agentRuntimeVerified, true);
  assert.equal(monitor.worldRuntimeVerified, true);
  assert.equal(monitor.gameplayRuntimeVerified, true);
  assert.equal(monitor.soakVerified, false);
});

test("L-10: enforces frozen Stage L stability thresholds before runtime_verified", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    fabricBound: true,
    neoforgeBound: true,
    forgeBound: true,
    playerSyncCount: 5,
    monsterSyncCount: 10,
    attackConfirmedCount: 4,
    duplicateAttacksIgnored: 1,
    forgeIsolationRejections: 1,
    recoveryResyncCount: 1,
    soakWallSecs: 1800,
    rssSlopeKbPerMin: 2048, // exceeds frozen 1024 KiB/min threshold
    heapGrowthKb: 1024,
    maxGcPauseMs: 12,
    overlayIpcP95Us: 8000,
    overlayIpcP99Us: 15000,
    threadDelta: 0,
    fdDelta: 1,
    mirrorAuthMismatchCount: 0,
    worldUnloadOverlayCleared: true,
  });

  const failed = tracker.getUnifiedRuntimeDashboard("runtime_verified");
  assert.equal(failed.verificationTier, "process_verified");
  assert.equal(failed.loaderMonitor.soakVerified, false);

  tracker.recordLoaderTelemetry({ rssSlopeKbPerMin: 120 });
  const passed = tracker.getUnifiedRuntimeDashboard("runtime_verified");
  assert.equal(passed.verificationTier, "runtime_verified");
  assert.equal(passed.loaderMonitor.soakVerified, true);
  assert.equal(passed.loaderMonitor.thirtyMinSoakVerified, true);
  assert.equal(passed.loaderMonitor.twoHourSoakVerified, false);
  assert.equal(passed.loaderMonitor.eightHourSoakVerified, false);
});

test("N-18/N-20: visual runtime monitor blocks certification without real graphical client evidence", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    clientVerified: true,
    worldVisualVerified: true,
    renderVerified: true,
    guiIntegrationVerified: true,
    visualRecoveryVerified: true,
    realGraphicalClientEvidence: false,
    activeGuiScreenId: "create:mechanical_press",
    renderQueueDrops: 0,
    reconciliationCount: 2,
  });

  const mockOnly = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(mockOnly.visualRuntime.visualRuntimeVerified, false);
  assert.equal(mockOnly.visualRuntime.activeGuiScreenId, "create:mechanical_press");

  tracker.recordLoaderTelemetry({ realGraphicalClientEvidence: true });
  const realClient = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(realClient.visualRuntime.visualRuntimeVerified, true);
});

test("O-18: mechanical runtime monitor gates crossLoaderMechanicalVerified", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    mechanicalModDiscoveryVerified: true,
    mechanicalAuthorityVerified: true,
    mechanicalIdempotentVerified: true,
    mechanicalGuiInputBoundaryVerified: false,
    mechanicalWorldConsistencyVerified: true,
    mechanicalRecoveryVerified: true,
    mechanicalDuplicateSuppressions: 1,
    mechanicalRejectedInputs: 2,
  });

  const partial = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(partial.mechanicalRuntime.crossLoaderMechanicalVerified, false);
  assert.equal(partial.mechanicalRuntime.duplicateSuppressions, 1);

  tracker.recordLoaderTelemetry({ mechanicalGuiInputBoundaryVerified: true });
  const full = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(full.mechanicalRuntime.crossLoaderMechanicalVerified, true);
  assert.equal(full.mechanicalRuntime.rejectedInputs, 2);
});

test("P-18: automation readiness requires all evidence and blocks real GUI injection", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    automationCommandSchemaVerified: true,
    automationExactlyOnceVerified: true,
    automationAuthorityExecutorVerified: true,
    automationStructureIdentityVerified: true,
    automationGuiAuthorizationVerified: true,
    automationChaosVerified: false,
    automationAuditChainValid: true,
    automationEvictedLateRejections: 3,
  });
  const partial = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(partial.mechanicalAutomation.mechanicalAutomationReady, false);
  assert.equal(partial.mechanicalAutomation.evictedLateRejections, 3);

  tracker.recordLoaderTelemetry({ automationChaosVerified: true });
  assert.equal(
    tracker.getUnifiedRuntimeDashboard("protocol_verified").mechanicalAutomation.mechanicalAutomationReady,
    true,
  );

  tracker.recordLoaderTelemetry({ automationRealGuiInjectionEnabled: true });
  assert.equal(
    tracker.getUnifiedRuntimeDashboard("protocol_verified").mechanicalAutomation.mechanicalAutomationReady,
    false,
  );
});

test("P2-19: TUI exposes ledger watermark, authority epoch, indeterminate count, and recovery", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    ledgerWatermark: 3,
    ledgerAuthorityEpoch: 2,
    ledgerIndeterminateCount: 1,
    ledgerCrashRecoveryVerified: true,
    ledgerAuthMode: "fnv1a_test_non_cryptographic",
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.ledgerWatermark, 3);
  assert.equal(dash.mechanicalAutomation.ledgerAuthorityEpoch, 2);
  assert.equal(dash.mechanicalAutomation.ledgerIndeterminateCount, 1);
  assert.equal(dash.mechanicalAutomation.crashRecoveryVerified, true);
  assert.equal(dash.mechanicalAutomation.authMode, "fnv1a_test_non_cryptographic");
});

test("P2-2-19: TUI tracks HMAC status, key rotation, checkpoint compaction, and symlink safety", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    ledgerAuthMode: "hmac_sha256_v1",
    hmacAuthVerified: true,
    keyRotationCount: 1,
    checkpointCount: 1,
    walCompactionCount: 1,
    symlinkSafetyVerified: true,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.authMode, "hmac_sha256_v1");
  assert.equal(dash.mechanicalAutomation.hmacAuthVerified, true);
  assert.equal(dash.mechanicalAutomation.keyRotationCount, 1);
  assert.equal(dash.mechanicalAutomation.checkpointCount, 1);
  assert.equal(dash.mechanicalAutomation.walCompactionCount, 1);
  assert.equal(dash.mechanicalAutomation.symlinkSafetyVerified, true);
});

test("P2-3-43: TUI tracks crash-window recovery, stale-epoch rejections, and ENOSPC fail-closed", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    durabilityVerified: true,
    crashWindowRecoveryVerified: true,
    staleEpochRejections: 2,
    enospcFailClosedVerified: true,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.durabilityVerified, true);
  assert.equal(dash.mechanicalAutomation.crashWindowRecoveryVerified, true);
  assert.equal(dash.mechanicalAutomation.staleEpochRejections, 2);
  assert.equal(dash.mechanicalAutomation.enospcFailClosedVerified, true);
  assert.equal(dash.loaderMonitor.twoHourSoakVerified, false);
  assert.equal(dash.loaderMonitor.eightHourSoakVerified, false);
});

test("P2-8: TUI records 8h skipped_by_policy and conditional production certification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    eightHourSoakPolicy: "skipped_by_policy",
    conditionalProductionCertified: true,
    realCreateModJarPresent: false,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.eightHourSoakPolicy, "skipped_by_policy");
  assert.equal(dash.mechanicalAutomation.conditionalProductionCertified, true);
  assert.equal(dash.mechanicalAutomation.realCreateModJarPresent, false);
});

test("P2-9: TUI tracks Create compat matrix and recipe model verification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    createCompatVerified: true,
    createRecipeModelVerified: true,
    realCreateModJarPresent: false,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.createCompatVerified, true);
  assert.equal(dash.mechanicalAutomation.createRecipeModelVerified, true);
  assert.equal(dash.mechanicalAutomation.realCreateModJarPresent, false);
});

test("P2-10: TUI tracks mechanical model correctness verification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    mechanicalModelCorrectnessVerified: true,
    eightHourSoakPolicy: "skipped_by_policy",
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.mechanicalModelCorrectnessVerified, true);
  assert.equal(dash.mechanicalAutomation.eightHourSoakPolicy, "skipped_by_policy");
});

test("P2-11: TUI tracks structure lifecycle verification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    structureLifecycleVerified: true,
    eightHourSoakPolicy: "skipped_by_policy",
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.structureLifecycleVerified, true);
});

test("P2-12: TUI tracks structure concurrency and convergence verification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    structureConcurrencyVerified: true,
    eightHourSoakPolicy: "skipped_by_policy",
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.structureConcurrencyVerified, true);
});

test("P2-13: TUI tracks atomic lifecycle persistence and mirror convergence", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    lifecycleAtomicPersistenceVerified: true,
    fullMirrorConvergenceVerified: true,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.lifecycleAtomicPersistenceVerified, true);
  assert.equal(dash.mechanicalAutomation.fullMirrorConvergenceVerified, true);
});

test("P2-14: TUI tracks lock lifecycle and long-sequence mirror convergence", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    lockLifecycleVerified: true,
    longMirrorConvergenceVerified: true,
    combinerProductReady: true,
    realCreateJarCalibrated: false,
    sessionPhase: "Running",
    lastRecoveryResult: "recovered:NeoForge:pid=1004",
    guiInputAuthVerified: true,
    mechExecAuthVerified: true,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.lockLifecycleVerified, true);
  assert.equal(dash.mechanicalAutomation.longMirrorConvergenceVerified, true);
  assert.equal(dash.mechanicalAutomation.combinerProductReady, true);
  assert.equal(dash.mechanicalAutomation.realCreateJarCalibrated, false);
  assert.equal(dash.mechanicalAutomation.sessionPhase, "Running");
  assert.equal(dash.mechanicalAutomation.lastRecoveryResult, "recovered:NeoForge:pid=1004");
  assert.equal(dash.mechanicalAutomation.guiInputAuthVerified, true);
  assert.equal(dash.mechanicalAutomation.mechExecAuthVerified, true);
});

test("P2-4-45: TUI tracks WAL conflict guard, FileLock, and Create drivetrain solver status", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    walConflictGuardVerified: true,
    ledgerFileLockVerified: true,
    createDrivetrainSolverVerified: true,
    realCreateModJarPresent: false,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.walConflictGuardVerified, true);
  assert.equal(dash.mechanicalAutomation.ledgerFileLockVerified, true);
  assert.equal(dash.mechanicalAutomation.createDrivetrainSolverVerified, true);
  assert.equal(dash.mechanicalAutomation.realCreateModJarPresent, false);
});

test("P2-5-45: TUI tracks Create JAR scanner and full WAL payload verification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    createJarScannerVerified: true,
    walFullPayloadVerified: true,
    realCreateModJarPresent: false,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.createJarScannerVerified, true);
  assert.equal(dash.mechanicalAutomation.walFullPayloadVerified, true);
  assert.equal(dash.mechanicalAutomation.realCreateModJarPresent, false);
});

test("P2-6-45: TUI tracks bounded WAL index, soak validator readiness, and Create version", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    walPayloadIndexBounded: true,
    soakValidatorReady: true,
    createVersionDetected: "6.0.4",
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.walPayloadIndexBounded, true);
  assert.equal(dash.mechanicalAutomation.soakValidatorReady, true);
  assert.equal(dash.mechanicalAutomation.createVersionDetected, "6.0.4");
});

test("P2-7-45: TUI tracks WAL index lifecycle consistency while 2h/8h remain pending", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    walIndexLifecycleVerified: true,
    walPayloadIndexBounded: true,
    realCreateModJarPresent: false,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.walIndexLifecycleVerified, true);
  assert.equal(dash.loaderMonitor.twoHourSoakVerified, false);
  assert.equal(dash.loaderMonitor.eightHourSoakVerified, false);
});

test("P2-8: TUI records 8h skipped_by_policy and conditional production certification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    eightHourSoakPolicy: "skipped_by_policy",
    conditionalProductionCertified: true,
    realCreateModJarPresent: false,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.eightHourSoakPolicy, "skipped_by_policy");
  assert.equal(dash.mechanicalAutomation.conditionalProductionCertified, true);
  assert.equal(dash.mechanicalAutomation.realCreateModJarPresent, false);
});

test("P2-9: TUI tracks Create compat matrix and recipe model verification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    createCompatVerified: true,
    createRecipeModelVerified: true,
    realCreateModJarPresent: false,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.createCompatVerified, true);
  assert.equal(dash.mechanicalAutomation.createRecipeModelVerified, true);
  assert.equal(dash.mechanicalAutomation.realCreateModJarPresent, false);
});

test("P2-10: TUI tracks mechanical model correctness verification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    mechanicalModelCorrectnessVerified: true,
    eightHourSoakPolicy: "skipped_by_policy",
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.mechanicalModelCorrectnessVerified, true);
  assert.equal(dash.mechanicalAutomation.eightHourSoakPolicy, "skipped_by_policy");
});

test("P2-11: TUI tracks structure lifecycle verification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    structureLifecycleVerified: true,
    eightHourSoakPolicy: "skipped_by_policy",
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.structureLifecycleVerified, true);
});

test("P2-12: TUI tracks structure concurrency and convergence verification", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    structureConcurrencyVerified: true,
    eightHourSoakPolicy: "skipped_by_policy",
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.structureConcurrencyVerified, true);
});

test("P2-13: TUI tracks atomic lifecycle persistence and mirror convergence", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    lifecycleAtomicPersistenceVerified: true,
    fullMirrorConvergenceVerified: true,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.lifecycleAtomicPersistenceVerified, true);
  assert.equal(dash.mechanicalAutomation.fullMirrorConvergenceVerified, true);
});

test("P2-14: TUI tracks lock lifecycle and long-sequence mirror convergence", () => {
  const tracker = new OrchestratorEventTracker();
  tracker.ingestSnapshot(validRaw(1));
  tracker.recordLoaderTelemetry({
    lockLifecycleVerified: true,
    longMirrorConvergenceVerified: true,
  });
  const dash = tracker.getUnifiedRuntimeDashboard("protocol_verified");
  assert.equal(dash.mechanicalAutomation.lockLifecycleVerified, true);
  assert.equal(dash.mechanicalAutomation.longMirrorConvergenceVerified, true);
});
