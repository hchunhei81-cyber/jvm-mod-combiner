# Stage 15 Verification Status

This document summarizes the verification status of the Stage 15 Java Agent bridges and helpers.
Statuses are strictly separated into:

- **`IMPLEMENTED`**: Code is present in the repository and compiles cleanly.
- **`MOCK_VERIFIED`**: Verified via deterministic unit tests / standalone Java self-tests (mocked state, no live Minecraft client).
- **`REAL_GAME_VERIFIED`**: Verified in a live dual-JVM Minecraft 1.21.4 gameplay session (Fabric + NeoForge).

---

## Component Matrix

| Component | File | Status | Verification Evidence |
| :--- | :--- | :--- | :--- |
| World-entry block reconciliation | `java_agent/WorldBlockReconcileHelper.java` | `MOCK_VERIFIED` | `WorldBlockReconcileHelper.main` self-test (throttled multi-tick scan, priority bed/door sync, epoch reset, pre-populated cache emit) |
| Paired two-block offset resolution (beds & doors) | `java_agent/CombinerBusAgent.java` (`resolvePairedTwoBlockOffset`) | `MOCK_VERIFIED` | `java_agent/TwoBlockPairSelfTest.java` (all 8 bed facing×part combos + symmetry, door lower/upper + symmetry, air/normal/null/malformed boundaries) |
| Container sync bridge (Chest / Furnace / etc.) | `java_agent/ContainerSyncBridge.java` | `MOCK_VERIFIED` | `ContainerSyncBridge.main` self-test (snapshot/delta/close JSON, seq/watermark anti-dupe, atomic out-of-range rollback, fail-closed gate) |
| Combat & ground drop sync bridge | `java_agent/CombatDropSyncBridge.java` | `MOCK_VERIFIED` | `CombatDropSyncBridge.main` self-test (spawn/update/despawn seq monotonicity, tombstone non-resurrection, pickup cooldown, fail-closed attack gate) |
| Live dual-JVM MC 1.21.4 gameplay E2E (Stage 15 bridges) | — | `NOT_YET_REAL_GAME_VERIFIED` | Pending live Fabric + NeoForge Minecraft 1.21.4 runtime session |

---

## Fail-Closed Safety Invariants

All high-risk cross-process mutation gates remain **DISABLED** (`false`):
- `ContainerSyncBridge.REAL_CROSS_PROCESS_CONTAINER_MUTATION_ENABLED == false`
- `CombatDropSyncBridge.REAL_CROSS_PROCESS_ATTACK_EXEC_ENABLED == false`
- `bus_test/` and `.gitignore` remain untouched.
