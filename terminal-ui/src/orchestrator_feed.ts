export type OrchestratorConnectionState =
  | "connected"
  | "reconnecting"
  | "disconnected";

export interface FaultRecord {
  seq: number;
  timestampMs: number;
  subsystem: "rust" | "swift" | "fabric" | "neoforge" | "ipc";
  message: string;
}

export interface OrchestratorFeedSnapshot {
  sessionId: string;
  stateVersion: number;
  seq: number;
  timestampMs: number;
  stale: boolean;
  historyIncomplete: boolean;
  sessionResetDetected: boolean;
  mutationGateEnabled: false;
  transactionReady: false;
  axExecutorEnabled: false;
  windowCount: number;
  topologyValid: boolean;
  displayCount: number;
  overlayStatus: string;
  consistency: string;
  requiresRepreflight: boolean;
  recentEventCount: number;
  droppedEvents: number;
}

export interface LoaderRuntimeTelemetry {
  fabricBound: boolean;
  neoforgeBound: boolean;
  forgeBound: boolean;
  playerSyncCount: number;
  monsterSyncCount: number;
  attackConfirmedCount: number;
  duplicateAttacksIgnored: number;
  timedOutIndeterminateCount: number;
  forgeIsolationRejections: number;
  recoveryResyncCount: number;
  soakWallSecs: number;
  worldLoaded?: boolean;
  dimension?: string;
  worldEpoch?: number;
  worldTicks?: number;
  dimensionSwitches?: number;
  entityDeathRemovals?: number;
  playerRespawns?: number;
  worldUnloads?: number;
  mirrorSimBlockedCount?: number;
  rssSlopeKbPerMin?: number;
  heapGrowthKb?: number;
  maxGcPauseMs?: number;
  overlayIpcP95Us?: number;
  overlayIpcP99Us?: number;
  threadDelta?: number;
  fdDelta?: number;
  mirrorAuthMismatchCount?: number;
  worldUnloadOverlayCleared?: boolean;
  databusThroughputOpsPerSec?: number;
  thirtyMinSoakCompleted?: boolean;
  twoHourSoakCompleted?: boolean;
  eightHourSoakCompleted?: boolean;
  clientVerified?: boolean;
  worldVisualVerified?: boolean;
  renderVerified?: boolean;
  guiIntegrationVerified?: boolean;
  visualRecoveryVerified?: boolean;
  realGraphicalClientEvidence?: boolean;
  activeGuiScreenId?: string;
  renderQueueDrops?: number;
  reconciliationCount?: number;
  mechanicalModDiscoveryVerified?: boolean;
  mechanicalAuthorityVerified?: boolean;
  mechanicalIdempotentVerified?: boolean;
  mechanicalGuiInputBoundaryVerified?: boolean;
  mechanicalWorldConsistencyVerified?: boolean;
  mechanicalRecoveryVerified?: boolean;
  mechanicalDuplicateSuppressions?: number;
  mechanicalRejectedInputs?: number;
  automationCommandSchemaVerified?: boolean;
  automationExactlyOnceVerified?: boolean;
  automationAuthorityExecutorVerified?: boolean;
  automationStructureIdentityVerified?: boolean;
  automationGuiAuthorizationVerified?: boolean;
  automationChaosVerified?: boolean;
  automationAuditChainValid?: boolean;
  automationRealGuiInjectionEnabled?: boolean;
  automationReplayed?: number;
  automationEvictedLateRejections?: number;
  automationIndeterminateTimeouts?: number;
  ledgerWatermark?: number;
  ledgerAuthorityEpoch?: number;
  ledgerIndeterminateCount?: number;
  ledgerCrashRecoveryVerified?: boolean;
  ledgerAuthMode?: string;
  hmacAuthVerified?: boolean;
  keyRotationCount?: number;
  checkpointCount?: number;
  walCompactionCount?: number;
  symlinkSafetyVerified?: boolean;
  durabilityVerified?: boolean;
  crashWindowRecoveryVerified?: boolean;
  staleEpochRejections?: number;
  enospcFailClosedVerified?: boolean;
  walConflictGuardVerified?: boolean;
  ledgerFileLockVerified?: boolean;
  createDrivetrainSolverVerified?: boolean;
  realCreateModJarPresent?: boolean;
  createJarScannerVerified?: boolean;
  walFullPayloadVerified?: boolean;
  walPayloadIndexBounded?: boolean;
  soakValidatorReady?: boolean;
  createVersionDetected?: string;
  walIndexLifecycleVerified?: boolean;
  eightHourSoakPolicy?: "pending" | "skipped_by_policy" | "verified";
  conditionalProductionCertified?: boolean;
  createCompatVerified?: boolean;
  createRecipeModelVerified?: boolean;
  mechanicalModelCorrectnessVerified?: boolean;
  structureLifecycleVerified?: boolean;
  structureConcurrencyVerified?: boolean;
  lifecycleAtomicPersistenceVerified?: boolean;
  fullMirrorConvergenceVerified?: boolean;
  lockLifecycleVerified?: boolean;
  longMirrorConvergenceVerified?: boolean;
  combinerProductReady?: boolean;
  realCreateJarCalibrated?: boolean;
  sessionPhase?: string;
  lastRecoveryResult?: string;
  guiInputAuthVerified?: boolean;
  mechExecAuthVerified?: boolean;
}

export interface OrchestratorFeedState {
  connection: OrchestratorConnectionState;
  reconnectAttempts: number;
  sessionId: string | null;
  lastStateVersion: number;
  lastSeq: number;
  totalDroppedEvents: number;
  hasEventGap: boolean;
  rebuildCount: number;
  totalIngestedSnapshots: number;
  totalIngestedEvents: number;
  lastIngestLatencyMs: number;
  maxIngestLatencyMs: number;
  eventsPerSec: number;
  stale: boolean;
  latestSnapshot: OrchestratorFeedSnapshot | null;
  faultHistory: FaultRecord[];
  droppedFaultCount: number;
  totalFaultCount: number;
  lastError: string | null;
}

const MAX_FAULT_HISTORY = 64;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function validateOrchestratorSnapshot(
  raw: unknown,
): OrchestratorFeedSnapshot {
  if (!isRecord(raw)) {
    throw new Error("Orchestrator snapshot must be a JSON object");
  }
  const sessionId =
    typeof raw.session_id === "string" && raw.session_id.length > 0
      ? raw.session_id
      : null;
  if (!sessionId) {
    throw new Error("Invalid orchestrator session_id");
  }
  const stateVersion = raw.state_version;
  const seq = raw.seq;
  const timestampMs = raw.timestamp_ms;
  if (
    typeof stateVersion !== "number" ||
    !Number.isSafeInteger(stateVersion) ||
    stateVersion < 0 ||
    typeof seq !== "number" ||
    !Number.isSafeInteger(seq) ||
    seq < 0 ||
    typeof timestampMs !== "number" ||
    !Number.isFinite(timestampMs)
  ) {
    throw new Error("Invalid orchestrator state_version, seq, or timestamp_ms");
  }
  if (
    typeof raw.mutation_gate_enabled !== "boolean" ||
    typeof raw.transaction_ready !== "boolean" ||
    typeof raw.ax_executor_enabled !== "boolean" ||
    raw.mutation_gate_enabled !== false ||
    raw.transaction_ready !== false ||
    raw.ax_executor_enabled !== false
  ) {
    throw new Error(
      "Safety invariant violated: mutation/transaction/AX must be false",
    );
  }
  if (!isRecord(raw.recovery)) {
    throw new Error("Missing orchestrator recovery object");
  }
  const recovery = raw.recovery;
  if (
    typeof recovery.overlay_status !== "string" ||
    typeof recovery.consistency !== "string" ||
    typeof recovery.requires_repreflight !== "boolean"
  ) {
    throw new Error("Invalid orchestrator recovery fields");
  }
  if (Array.isArray(raw.recent_events)) {
    for (const ev of raw.recent_events) {
      if (!isRecord(ev)) {
        throw new Error("Invalid orchestrator event record");
      }
      if (
        typeof ev.seq !== "number" ||
        !Number.isSafeInteger(ev.seq) ||
        ev.seq > seq ||
        typeof ev.state_version !== "number" ||
        !Number.isSafeInteger(ev.state_version) ||
        ev.state_version > stateVersion
      ) {
        throw new Error(
          "Snapshot and event state_version/seq consistency violated",
        );
      }
    }
  }
  const dropped =
    typeof raw.dropped_events === "number" &&
    Number.isSafeInteger(raw.dropped_events) &&
    raw.dropped_events >= 0
      ? raw.dropped_events
      : 0;

  return {
    sessionId,
    stateVersion,
    seq,
    timestampMs,
    stale: Boolean(raw.stale),
    historyIncomplete: Boolean(raw.history_incomplete) || dropped > 0,
    sessionResetDetected: Boolean(raw.session_reset_detected),
    mutationGateEnabled: false,
    transactionReady: false,
    axExecutorEnabled: false,
    windowCount: typeof raw.window_count === "number" ? raw.window_count : 0,
    topologyValid: Boolean(raw.topology_valid),
    displayCount: typeof raw.display_count === "number" ? raw.display_count : 0,
    overlayStatus: recovery.overlay_status,
    consistency: recovery.consistency,
    requiresRepreflight: recovery.requires_repreflight,
    recentEventCount:
      typeof raw.recent_event_count === "number" ? raw.recent_event_count : 0,
    droppedEvents: dropped,
  };
}

export class OrchestratorEventTracker {
  private firstSnapshotTimestampMs: number | null = null;
  private latencySamplesMs: number[] = [];
  private gapDetectedAtMs: number | null = null;
  private lastSnapshotRebuildLatencyMs = 0;
  private lastEventGapRecoveryLatencyMs = 0;
  private loaderTelemetry: LoaderRuntimeTelemetry = {
    fabricBound: false,
    neoforgeBound: false,
    forgeBound: false,
    playerSyncCount: 0,
    monsterSyncCount: 0,
    attackConfirmedCount: 0,
    duplicateAttacksIgnored: 0,
    timedOutIndeterminateCount: 0,
    forgeIsolationRejections: 0,
    recoveryResyncCount: 0,
    soakWallSecs: 0,
    worldLoaded: false,
    dimension: "minecraft:overworld",
    worldEpoch: 0,
    worldTicks: 0,
    dimensionSwitches: 0,
    entityDeathRemovals: 0,
    playerRespawns: 0,
    worldUnloads: 0,
    mirrorSimBlockedCount: 0,
    rssSlopeKbPerMin: 0,
    heapGrowthKb: 0,
    maxGcPauseMs: 0,
    overlayIpcP95Us: 0,
    overlayIpcP99Us: 0,
    threadDelta: 0,
    fdDelta: 0,
    mirrorAuthMismatchCount: 0,
    worldUnloadOverlayCleared: false,
  };
  private state: OrchestratorFeedState = {
    connection: "disconnected",
    reconnectAttempts: 0,
    sessionId: null,
    lastStateVersion: 0,
    lastSeq: 0,
    totalDroppedEvents: 0,
    hasEventGap: false,
    rebuildCount: 0,
    totalIngestedSnapshots: 0,
    totalIngestedEvents: 0,
    lastIngestLatencyMs: 0,
    maxIngestLatencyMs: 0,
    eventsPerSec: 0,
    stale: false,
    latestSnapshot: null,
    faultHistory: [],
    droppedFaultCount: 0,
    totalFaultCount: 0,
    lastError: null,
  };

  getState(): OrchestratorFeedState {
    return {
      ...this.state,
      faultHistory: [...this.state.faultHistory],
    };
  }

  isDataFresh(nowMs: number, maxAgeMs: number): boolean {
    if (this.state.connection !== "connected" || this.state.stale) {
      return false;
    }
    if (!this.state.latestSnapshot) {
      return false;
    }
    return nowMs - this.state.latestSnapshot.timestampMs <= maxAgeMs;
  }

  ingestSnapshot(
    raw: unknown,
    receivedAtMs?: number,
  ): OrchestratorFeedSnapshot {
    const snap = validateOrchestratorSnapshot(raw);
    const sessionChanged =
      this.state.sessionId !== null && this.state.sessionId !== snap.sessionId;

    if (!sessionChanged && snap.stateVersion < this.state.lastStateVersion) {
      throw new Error(
        `State version regression in ${snap.sessionId}: ${snap.stateVersion} < ${this.state.lastStateVersion}`,
      );
    }

    if (sessionChanged || snap.sessionResetDetected) {
      this.recordFault({
        seq: snap.seq,
        timestampMs: snap.timestampMs,
        subsystem: "rust",
        message: `Orchestrator session reset (${this.state.sessionId ?? "none"} -> ${snap.sessionId})`,
      });
    }

    const seqGap =
      !sessionChanged && this.state.lastSeq > 0 && snap.seq > this.state.lastSeq + 1
        ? snap.seq - this.state.lastSeq - 1
        : 0;
    const droppedDelta = Math.max(snap.droppedEvents, seqGap);

    if (droppedDelta > 0) {
      this.recordFault({
        seq: snap.seq,
        timestampMs: snap.timestampMs,
        subsystem: "ipc",
        message: `Detected ${droppedDelta} dropped orchestrator event(s)`,
      });
    }
    if (snap.requiresRepreflight) {
      this.recordFault({
        seq: snap.seq,
        timestampMs: snap.timestampMs,
        subsystem: snap.overlayStatus === "exited_unexpectedly" ? "swift" : "rust",
        message: `Repreflight required (${snap.consistency})`,
      });
    }

    if (this.firstSnapshotTimestampMs === null) {
      this.firstSnapshotTimestampMs = snap.timestampMs;
    }
    const latency =
      receivedAtMs !== undefined
        ? Math.max(0, receivedAtMs - snap.timestampMs)
        : 0;
    this.latencySamplesMs.push(latency);
    if (this.latencySamplesMs.length > 4096) {
      this.latencySamplesMs.shift();
    }
    const nextHasEventGap =
      this.state.hasEventGap ||
      droppedDelta > 0 ||
      snap.historyIncomplete ||
      sessionChanged ||
      snap.sessionResetDetected;
    if (nextHasEventGap && !this.state.hasEventGap) {
      this.gapDetectedAtMs = receivedAtMs ?? snap.timestampMs;
    }
    const totalEvents = this.state.totalIngestedEvents + snap.recentEventCount;
    const elapsedSec = Math.max(
      0.001,
      (snap.timestampMs - this.firstSnapshotTimestampMs) / 1000,
    );
    const eventsPerSec =
      snap.timestampMs > this.firstSnapshotTimestampMs
        ? totalEvents / elapsedSec
        : totalEvents;

    this.state = {
      ...this.state,
      connection: "connected",
      reconnectAttempts: 0,
      sessionId: snap.sessionId,
      lastStateVersion: snap.stateVersion,
      lastSeq: snap.seq,
      totalDroppedEvents: this.state.totalDroppedEvents + droppedDelta,
      hasEventGap:
        this.state.hasEventGap ||
        droppedDelta > 0 ||
        snap.historyIncomplete ||
        sessionChanged ||
        snap.sessionResetDetected,
      totalIngestedSnapshots: this.state.totalIngestedSnapshots + 1,
      totalIngestedEvents: totalEvents,
      lastIngestLatencyMs: latency,
      maxIngestLatencyMs: Math.max(this.state.maxIngestLatencyMs, latency),
      eventsPerSec,
      stale: snap.stale,
      latestSnapshot: snap,
      lastError: null,
    };
    return snap;
  }

  /// Explicitly rebuilds clean TUI state from a fresh authoritative Snapshot after
  /// session reset or event gap, preserving the fault timeline and incrementing `rebuildCount`.
  rebuildFromSnapshot(
    raw: unknown,
    receivedAtMs?: number,
  ): OrchestratorFeedSnapshot {
    const t0 = Date.now();
    const snap = this.ingestSnapshot(raw, receivedAtMs);
    this.lastSnapshotRebuildLatencyMs = Math.max(0, Date.now() - t0);
    if (this.gapDetectedAtMs !== null) {
      const recoveryEnd = receivedAtMs ?? snap.timestampMs;
      this.lastEventGapRecoveryLatencyMs = Math.max(
        0,
        recoveryEnd - this.gapDetectedAtMs,
      );
      this.gapDetectedAtMs = null;
    }
    this.state = {
      ...this.state,
      hasEventGap: false,
      rebuildCount: this.state.rebuildCount + 1,
    };
    return snap;
  }

  queryFaults(filter?: {
    subsystem?: FaultRecord["subsystem"];
    sinceSeq?: number;
    limit?: number;
  }): FaultRecord[] {
    let list = this.state.faultHistory;
    if (filter?.subsystem) {
      list = list.filter((f) => f.subsystem === filter.subsystem);
    }
    if (filter?.sinceSeq !== undefined) {
      const minSeq = filter.sinceSeq;
      list = list.filter((f) => f.seq >= minSeq);
    }
    if (filter?.limit !== undefined && filter.limit >= 0) {
      list = list.slice(-filter.limit);
    }
    return [...list];
  }

  getObservabilitySummary() {
    const sorted = [...this.latencySamplesMs].sort((a, b) => a - b);
    const pct = (p: number) =>
      sorted.length === 0
        ? 0
        : sorted[Math.min(sorted.length - 1, Math.floor((sorted.length * p) / 100))];
    return {
      connection: this.state.connection,
      stale: this.state.stale,
      hasEventGap: this.state.hasEventGap,
      rebuildCount: this.state.rebuildCount,
      totalIngestedSnapshots: this.state.totalIngestedSnapshots,
      totalIngestedEvents: this.state.totalIngestedEvents,
      lastIngestLatencyMs: this.state.lastIngestLatencyMs,
      p50_ingest_latency_ms: pct(50),
      p95_ingest_latency_ms: pct(95),
      p99_ingest_latency_ms: pct(99),
      max_ingest_latency_ms: this.state.maxIngestLatencyMs,
      maxIngestLatencyMs: this.state.maxIngestLatencyMs,
      events_per_second: this.state.eventsPerSec,
      eventsPerSec: this.state.eventsPerSec,
      snapshot_rebuild_latency_ms: this.lastSnapshotRebuildLatencyMs,
      event_gap_recovery_latency_ms: this.lastEventGapRecoveryLatencyMs,
      faultCount: this.state.faultHistory.length,
      droppedFaultCount: this.state.droppedFaultCount,
    };
  }

  recordLoaderTelemetry(update: Partial<LoaderRuntimeTelemetry>): void {
    this.loaderTelemetry = {
      ...this.loaderTelemetry,
      ...update,
    };
  }

  getLoaderRuntimeMonitor(): LoaderRuntimeTelemetry & {
    crossJvmLoopReady: boolean;
    agentRuntimeVerified: boolean;
    worldRuntimeVerified: boolean;
    gameplayRuntimeVerified: boolean;
    soakVerified: boolean;
    thirtyMinSoakVerified: boolean;
    twoHourSoakVerified: boolean;
    eightHourSoakVerified: boolean;
    runtimeVerifiedEligible: boolean;
  } {
    const t = this.loaderTelemetry;
    const agentRuntimeVerified = t.fabricBound && t.neoforgeBound && t.forgeBound;
    const crossJvmLoopReady =
      agentRuntimeVerified &&
      t.playerSyncCount > 0 &&
      t.monsterSyncCount > 0 &&
      t.attackConfirmedCount > 0 &&
      t.duplicateAttacksIgnored > 0 &&
      t.forgeIsolationRejections > 0 &&
      t.recoveryResyncCount > 0;
    const worldRuntimeVerified =
      agentRuntimeVerified &&
      Boolean(t.worldLoaded) &&
      (t.worldTicks ?? 0) > 0 &&
      (t.dimensionSwitches ?? 0) > 0 &&
      (t.entityDeathRemovals ?? 0) > 0 &&
      (t.playerRespawns ?? 0) > 0 &&
      (t.worldUnloads ?? 0) > 0 &&
      (t.mirrorSimBlockedCount ?? 0) > 0;
    const gameplayRuntimeVerified =
      crossJvmLoopReady && t.attackConfirmedCount > 0 && t.duplicateAttacksIgnored > 0;
    const soakBasePasses =
      crossJvmLoopReady &&
      (t.rssSlopeKbPerMin ?? 0) <= 1024 &&
      (t.heapGrowthKb ?? 0) <= 65536 &&
      (t.maxGcPauseMs ?? 0) <= 250 &&
      (t.overlayIpcP95Us ?? 0) <= 25000 &&
      (t.overlayIpcP99Us ?? 0) <= 50000 &&
      (t.threadDelta ?? 0) <= 16 &&
      (t.fdDelta ?? 0) <= 32 &&
      (t.mirrorAuthMismatchCount ?? 0) === 0;
    const thirtyMinSoakVerified =
      soakBasePasses &&
      t.soakWallSecs >= 1800 &&
      (t.thirtyMinSoakCompleted ?? t.soakWallSecs >= 1800);
    const twoHourSoakVerified =
      soakBasePasses && t.soakWallSecs >= 7200 && Boolean(t.twoHourSoakCompleted);
    const eightHourSoakVerified =
      soakBasePasses && t.soakWallSecs >= 28800 && Boolean(t.eightHourSoakCompleted);
    const soakVerified = thirtyMinSoakVerified;
    const runtimeVerifiedEligible = soakVerified;
    return {
      ...t,
      crossJvmLoopReady,
      agentRuntimeVerified,
      worldRuntimeVerified,
      gameplayRuntimeVerified,
      soakVerified,
      thirtyMinSoakVerified,
      twoHourSoakVerified,
      eightHourSoakVerified,
      runtimeVerifiedEligible,
    };
  }

  getUnifiedRuntimeDashboard(
    verificationTier:
      | "protocol_verified"
      | "process_verified"
      | "runtime_verified"
      | "blocked_missing_java21" = "protocol_verified",
  ) {
    const snap = this.state.latestSnapshot;
    const monitor = this.getLoaderRuntimeMonitor();
    // J-17: Never allow runtime_verified unless full cross-JVM loop & 30m soak evidence is present
    // and all window mutation gates remain disabled.
    const effectiveTier =
      verificationTier === "runtime_verified" &&
      (!monitor.runtimeVerifiedEligible ||
        snap?.mutationGateEnabled ||
        snap?.transactionReady ||
        snap?.axExecutorEnabled)
        ? monitor.fabricBound && monitor.neoforgeBound && monitor.forgeBound
          ? "process_verified"
          : "protocol_verified"
        : verificationTier;
    const visualRuntimeVerified =
      !snap?.mutationGateEnabled &&
      !snap?.transactionReady &&
      !snap?.axExecutorEnabled &&
      Boolean(monitor.clientVerified) &&
      Boolean(monitor.worldVisualVerified) &&
      Boolean(monitor.renderVerified) &&
      Boolean(monitor.guiIntegrationVerified) &&
      Boolean(monitor.visualRecoveryVerified) &&
      Boolean(monitor.realGraphicalClientEvidence);
    const crossLoaderMechanicalVerified =
      !snap?.mutationGateEnabled &&
      !snap?.transactionReady &&
      !snap?.axExecutorEnabled &&
      Boolean(monitor.mechanicalModDiscoveryVerified) &&
      Boolean(monitor.mechanicalAuthorityVerified) &&
      Boolean(monitor.mechanicalIdempotentVerified) &&
      Boolean(monitor.mechanicalGuiInputBoundaryVerified) &&
      Boolean(monitor.mechanicalWorldConsistencyVerified) &&
      Boolean(monitor.mechanicalRecoveryVerified);
    // P-18: protocol-level automation readiness; real GUI injection must stay disabled.
    const mechanicalAutomationReady =
      !snap?.mutationGateEnabled &&
      !snap?.transactionReady &&
      !snap?.axExecutorEnabled &&
      !monitor.automationRealGuiInjectionEnabled &&
      Boolean(monitor.automationCommandSchemaVerified) &&
      Boolean(monitor.automationExactlyOnceVerified) &&
      Boolean(monitor.automationAuthorityExecutorVerified) &&
      Boolean(monitor.automationStructureIdentityVerified) &&
      Boolean(monitor.automationGuiAuthorizationVerified) &&
      Boolean(monitor.automationChaosVerified) &&
      Boolean(monitor.automationAuditChainValid);
    return {
      verificationTier: effectiveTier,
      loaderMonitor: monitor,
      visualRuntime: {
        clientVerified: Boolean(monitor.clientVerified),
        worldVisualVerified: Boolean(monitor.worldVisualVerified),
        renderVerified: Boolean(monitor.renderVerified),
        guiIntegrationVerified: Boolean(monitor.guiIntegrationVerified),
        recoveryVerified: Boolean(monitor.visualRecoveryVerified),
        realGraphicalClientEvidence: Boolean(monitor.realGraphicalClientEvidence),
        visualRuntimeVerified,
        activeGuiScreenId: monitor.activeGuiScreenId ?? "none",
        renderQueueDrops: monitor.renderQueueDrops ?? 0,
        reconciliationCount: monitor.reconciliationCount ?? 0,
      },
      mechanicalRuntime: {
        modDiscoveryVerified: Boolean(monitor.mechanicalModDiscoveryVerified),
        createStateAuthorityVerified: Boolean(monitor.mechanicalAuthorityVerified),
        idempotentInteractionVerified: Boolean(monitor.mechanicalIdempotentVerified),
        guiInputBoundaryVerified: Boolean(monitor.mechanicalGuiInputBoundaryVerified),
        worldGuiConsistencyVerified: Boolean(monitor.mechanicalWorldConsistencyVerified),
        recoveryVerified: Boolean(monitor.mechanicalRecoveryVerified),
        crossLoaderMechanicalVerified,
        duplicateSuppressions: monitor.mechanicalDuplicateSuppressions ?? 0,
        rejectedInputs: monitor.mechanicalRejectedInputs ?? 0,
      },
      mechanicalAutomation: {
        commandSchemaVerified: Boolean(monitor.automationCommandSchemaVerified),
        exactlyOnceVerified: Boolean(monitor.automationExactlyOnceVerified),
        authorityExecutorVerified: Boolean(monitor.automationAuthorityExecutorVerified),
        structureIdentityVerified: Boolean(monitor.automationStructureIdentityVerified),
        guiAuthorizationVerified: Boolean(monitor.automationGuiAuthorizationVerified),
        chaosVerified: Boolean(monitor.automationChaosVerified),
        auditChainValid: Boolean(monitor.automationAuditChainValid),
        realGuiInjectionEnabled: Boolean(monitor.automationRealGuiInjectionEnabled),
        mechanicalAutomationReady,
        replayed: monitor.automationReplayed ?? 0,
        evictedLateRejections: monitor.automationEvictedLateRejections ?? 0,
        indeterminateTimeouts: monitor.automationIndeterminateTimeouts ?? 0,
        ledgerWatermark: monitor.ledgerWatermark ?? 0,
        ledgerAuthorityEpoch: monitor.ledgerAuthorityEpoch ?? 0,
        ledgerIndeterminateCount: monitor.ledgerIndeterminateCount ?? 0,
        crashRecoveryVerified: Boolean(monitor.ledgerCrashRecoveryVerified),
        authMode: monitor.ledgerAuthMode ?? "fnv1a_test_non_cryptographic",
        hmacAuthVerified: Boolean(monitor.hmacAuthVerified),
        keyRotationCount: monitor.keyRotationCount ?? 0,
        checkpointCount: monitor.checkpointCount ?? 0,
        walCompactionCount: monitor.walCompactionCount ?? 0,
        symlinkSafetyVerified: Boolean(monitor.symlinkSafetyVerified),
        durabilityVerified: Boolean(monitor.durabilityVerified),
        crashWindowRecoveryVerified: Boolean(monitor.crashWindowRecoveryVerified),
        staleEpochRejections: monitor.staleEpochRejections ?? 0,
        enospcFailClosedVerified: Boolean(monitor.enospcFailClosedVerified),
        walConflictGuardVerified: Boolean(monitor.walConflictGuardVerified),
        ledgerFileLockVerified: Boolean(monitor.ledgerFileLockVerified),
        createDrivetrainSolverVerified: Boolean(monitor.createDrivetrainSolverVerified),
        realCreateModJarPresent: Boolean(monitor.realCreateModJarPresent),
        createJarScannerVerified: Boolean(monitor.createJarScannerVerified),
        walFullPayloadVerified: Boolean(monitor.walFullPayloadVerified),
        walPayloadIndexBounded: Boolean(monitor.walPayloadIndexBounded),
        soakValidatorReady: Boolean(monitor.soakValidatorReady),
        createVersionDetected: monitor.createVersionDetected ?? null,
        walIndexLifecycleVerified: Boolean(monitor.walIndexLifecycleVerified),
        eightHourSoakPolicy: monitor.eightHourSoakPolicy ?? "pending",
        conditionalProductionCertified: Boolean(monitor.conditionalProductionCertified),
        createCompatVerified: Boolean(monitor.createCompatVerified),
        createRecipeModelVerified: Boolean(monitor.createRecipeModelVerified),
        mechanicalModelCorrectnessVerified: Boolean(monitor.mechanicalModelCorrectnessVerified),
        structureLifecycleVerified: Boolean(monitor.structureLifecycleVerified),
        structureConcurrencyVerified: Boolean(monitor.structureConcurrencyVerified),
        lifecycleAtomicPersistenceVerified: Boolean(monitor.lifecycleAtomicPersistenceVerified),
        fullMirrorConvergenceVerified: Boolean(monitor.fullMirrorConvergenceVerified),
        lockLifecycleVerified: Boolean(monitor.lockLifecycleVerified),
        longMirrorConvergenceVerified: Boolean(monitor.longMirrorConvergenceVerified),
        combinerProductReady: Boolean(monitor.combinerProductReady),
        realCreateJarCalibrated: Boolean(monitor.realCreateJarCalibrated),
        sessionPhase: monitor.sessionPhase ? String(monitor.sessionPhase) : "Stopped",
        lastRecoveryResult: monitor.lastRecoveryResult ? String(monitor.lastRecoveryResult) : "",
        guiInputAuthVerified: Boolean(monitor.guiInputAuthVerified),
        mechExecAuthVerified: Boolean(monitor.mechExecAuthVerified),
      },
      databus: {
        connection: this.state.connection,
        hasEventGap: this.state.hasEventGap,
        droppedEvents: this.state.totalDroppedEvents,
      },
      jvm: {
        sessionId: this.state.sessionId,
        windowCount: snap?.windowCount ?? 0,
        requiresRepreflight: snap?.requiresRepreflight ?? true,
      },
      window: {
        stateVersion: this.state.lastStateVersion,
        topologyValid: snap?.topologyValid ?? false,
        displayCount: snap?.displayCount ?? 0,
      },
      overlay: {
        status: snap?.overlayStatus ?? "unknown",
        consistency: snap?.consistency ?? "unknown",
      },
      safety: {
        mutationGateEnabled: snap?.mutationGateEnabled ?? false,
        transactionReady: snap?.transactionReady ?? false,
        axExecutorEnabled: snap?.axExecutorEnabled ?? false,
      },
    };
  }

  markDisconnected(reason: string, timestampMs = Date.now()): void {
    this.recordFault({
      seq: this.state.lastSeq,
      timestampMs,
      subsystem: "ipc",
      message: `Disconnected: ${reason}`,
    });
    this.state = {
      ...this.state,
      connection: "disconnected",
      stale: true,
      lastError: reason,
    };
  }

  markReconnecting(): number {
    const nextAttempts = this.state.reconnectAttempts + 1;
    this.state = {
      ...this.state,
      connection: "reconnecting",
      stale: true,
      reconnectAttempts: nextAttempts,
    };
    return nextAttempts;
  }

  private recordFault(fault: FaultRecord): void {
    const next = [...this.state.faultHistory, fault];
    let droppedNow = 0;
    if (next.length > MAX_FAULT_HISTORY) {
      droppedNow = next.length - MAX_FAULT_HISTORY;
      next.splice(0, droppedNow);
    }
    this.state.faultHistory = next;
    this.state.droppedFaultCount += droppedNow;
    this.state.totalFaultCount += 1;
  }
}
