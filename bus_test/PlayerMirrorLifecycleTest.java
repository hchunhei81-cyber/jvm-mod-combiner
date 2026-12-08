import java.util.ArrayDeque;
import java.util.Queue;

public final class PlayerMirrorLifecycleTest {
    private static int assertions;

    private static void check(boolean condition, String message) {
        assertions++;
        if (!condition) {
            throw new AssertionError(message);
        }
        System.out.println("[PASS] " + message);
    }

    private static final class Harness {
        private final PlayerMirrorCleanupCoordinator coordinator =
                new PlayerMirrorCleanupCoordinator();
        private final Queue<Runnable> clientThread = new ArrayDeque<>();
        private long generation;
        private boolean connected;
        private boolean barrier;
        private long lastReceiveAt;
        private boolean mirrorPresent;
        private boolean cleanupSucceeds = true;
        private boolean injectHeartbeatDuringRemoval;
        private int removals;
        private int appliedWorldChanges;

        long connect() {
            generation++;
            connected = true;
            barrier = true;
            lastReceiveAt = 0L;
            return generation;
        }

        long disconnect() {
            generation++;
            connected = false;
            lastReceiveAt = 0L;
            return generation;
        }

        boolean schedule(String reason, long requestedGeneration,
                         int condition, long expectedReceiveAt) {
            if (!PlayerMirrorCleanupCoordinator.shouldSchedule(
                    true, mirrorPresent, condition)) {
                return false;
            }

            Object lease = coordinator.tryAcquire();
            if (lease == null) {
                return false;
            }

            clientThread.add(() -> {
                try {
                    if (!PlayerMirrorCleanupCoordinator.isEligible(
                            generation,
                            requestedGeneration,
                            connected,
                            condition,
                            lastReceiveAt,
                            expectedReceiveAt,
                            10_000L,
                            3_000L)) {
                        return;
                    }

                    boolean removed = remove(reason);

                    if (PlayerMirrorCleanupCoordinator.shouldClearHeartbeat(
                            removed,
                            generation,
                            requestedGeneration,
                            connected,
                            lastReceiveAt,
                            expectedReceiveAt)) {
                        lastReceiveAt = 0L;
                    }

                    if (PlayerMirrorCleanupCoordinator.shouldReleaseReconnectBarrier(
                            removed,
                            generation,
                            requestedGeneration,
                            connected)) {
                        barrier = false;
                    }
                } finally {
                    coordinator.release(lease);
                }
            });
            return true;
        }

        private boolean remove(String reason) {
            if (!cleanupSucceeds) {
                return false;
            }
            removals++;
            if (injectHeartbeatDuringRemoval) {
                receiveHeartbeatDuringRemoval();
            }
            mirrorPresent = false;
            return true;
        }

        private void receiveHeartbeatDuringRemoval() {
            lastReceiveAt = 11_000L;
            clientThread.add(() -> {
                if (connected && !barrier) {
                    mirrorPresent = true;
                    appliedWorldChanges++;
                }
            });
        }

        void runNext() {
            Runnable task = clientThread.poll();
            if (task == null) {
                throw new AssertionError("Expected queued client-thread task");
            }
            task.run();
        }

        void monitor() {
            if (connected && barrier) {
                schedule("reconnect", generation, 2, 0L);
            } else if (!connected && mirrorPresent) {
                schedule("disconnect", generation, 0, 0L);
            } else if (connected && lastReceiveAt > 0L
                    && 10_000L - lastReceiveAt > 3_000L) {
                schedule("heartbeat-timeout", generation, 1, lastReceiveAt);
            }
        }
    }

    private static void schedulingAndEmptyMirror() {
        check(PlayerMirrorCleanupCoordinator.shouldSchedule(
                        true, false, 2),
                "reconnect cleanup schedules even when mirror is null");

        check(!PlayerMirrorCleanupCoordinator.shouldSchedule(
                        true, false, 0),
                "disconnect cleanup does not schedule without a mirror");

        check(!PlayerMirrorCleanupCoordinator.shouldSchedule(
                        false, true, 2),
                "cleanup does not schedule without Minecraft client");

        Harness h = new Harness();
        long generation = h.connect();
        check(h.schedule("reconnect", generation, 2, 0L),
                "empty-mirror reconnect cleanup is queued");
        check(h.barrier,
                "reconnect barrier remains closed before client-thread confirmation");
        h.runNext();
        check(!h.barrier,
                "client thread confirms empty mirror and releases reconnect barrier");
    }

    private static void staleGenerationCannotReleaseBarrier() {
        Harness h = new Harness();
        long oldGeneration = h.connect();
        h.mirrorPresent = true;
        check(h.schedule("old", oldGeneration, 2, 0L),
                "old-generation cleanup queued");

        h.disconnect();
        long newGeneration = h.connect();
        h.mirrorPresent = true;

        h.runNext();
        check(h.barrier,
                "old generation cannot release new reconnect barrier");
        check(h.mirrorPresent,
                "stale task cannot remove new-generation mirror");

        h.monitor();
        check(h.clientThread.size() == 1,
                "monitor retries after stale task releases its lease");
        h.runNext();
        check(!h.barrier,
                "current generation cleanup releases barrier");
    }

    private static void cleanupFailureRetries() {
        Harness h = new Harness();
        long generation = h.connect();
        h.mirrorPresent = true;
        h.cleanupSucceeds = false;

        check(h.schedule("failure", generation, 2, 0L),
                "cleanup failure test task queued");
        h.runNext();
        check(h.barrier,
                "failed mirror removal keeps reconnect barrier closed");
        check(h.mirrorPresent,
                "failed mirror removal retains mirror reference");

        h.cleanupSucceeds = true;
        h.monitor();
        check(h.clientThread.size() == 1,
                "monitor retries after failed cleanup");
        h.runNext();
        check(!h.barrier,
                "successful retry releases reconnect barrier");
        check(!h.mirrorPresent,
                "successful retry removes mirror");
    }

    private static void leaseOwnership() {
        PlayerMirrorCleanupCoordinator c =
                new PlayerMirrorCleanupCoordinator();
        Object first = c.tryAcquire();
        check(first != null && c.isPending(),
                "first cleanup obtains pending lease");
        check(c.tryAcquire() == null,
                "duplicate cleanup cannot acquire concurrent lease");

        c.release(first);
        Object second = c.tryAcquire();
        check(second != null,
                "new cleanup acquires lease after release");

        c.release(first);
        check(c.isPending(),
                "stale lease cannot release newer cleanup lease");

        c.release(second);
        check(!c.isPending(),
                "owning lease releases its pending state");
    }

    private static void heartbeatRace() {
        long generation = 7L;
        long expected = 5_000L;

        check(PlayerMirrorCleanupCoordinator.isEligible(
                        generation, generation, true, 1,
                        expected, expected, 9_000L, 3_000L),
                "unchanged stale heartbeat permits timeout cleanup");

        check(!PlayerMirrorCleanupCoordinator.isEligible(
                        generation, generation, true, 1,
                        8_500L, expected, 9_000L, 3_000L),
                "new heartbeat invalidates queued timeout cleanup");

        check(!PlayerMirrorCleanupCoordinator.shouldClearHeartbeat(
                        true, generation, generation, true,
                        8_500L, expected),
                "cleanup cannot clear a newer heartbeat");

        check(PlayerMirrorCleanupCoordinator.shouldClearHeartbeat(
                        true, generation, generation, true,
                        expected, expected),
                "successful timeout cleanup clears only its unchanged heartbeat");

        check(!PlayerMirrorCleanupCoordinator.shouldClearHeartbeat(
                        false, generation, generation, true,
                        expected, expected),
                "failed timeout cleanup preserves stale heartbeat for retry");
    }

    private static void cleanupEligibility() {
        check(PlayerMirrorCleanupCoordinator.isEligible(
                        4L, 4L, false, 0,
                        0L, 0L, 10_000L, 3_000L),
                "disconnect cleanup requires and accepts disconnected state");

        check(!PlayerMirrorCleanupCoordinator.isEligible(
                        4L, 4L, true, 0,
                        0L, 0L, 10_000L, 3_000L),
                "disconnect cleanup rejected after reconnect");

        check(PlayerMirrorCleanupCoordinator.isEligible(
                        4L, 4L, true, 2,
                        0L, 0L, 10_000L, 3_000L),
                "reconnect cleanup accepted only for connected generation");

        check(!PlayerMirrorCleanupCoordinator.isEligible(
                        4L, 4L, false, 2,
                        0L, 0L, 10_000L, 3_000L),
                "reconnect cleanup rejected after disconnect");

        check(!PlayerMirrorCleanupCoordinator.isEligible(
                        4L, 4L, true, 99,
                        0L, 0L, 10_000L, 3_000L),
                "unknown cleanup condition fails closed");
    }

    private static void heartbeatArrivingDuringCleanupRunsAfterIt() {
        Harness h = new Harness();
        long generation = h.connect();
        h.barrier = false;
        h.mirrorPresent = true;
        h.lastReceiveAt = 5_000L;

        check(h.schedule("heartbeat-timeout", generation, 1, 5_000L),
                "timeout cleanup is queued before later heartbeat");

        // Inject a network-thread heartbeat from inside remove(), while
        // cleanup is executing on the client thread. Its mirror update
        // must remain queued until the current removal finishes.
        h.injectHeartbeatDuringRemoval = true;
        h.runNext();
        check(!h.mirrorPresent,
                "cleanup completes before heartbeat mirror update");
        check(h.lastReceiveAt == 11_000L,
                "heartbeat timestamp is preserved across cleanup");

        h.runNext();
        check(h.mirrorPresent && h.appliedWorldChanges == 1,
                "later heartbeat update executes after cleanup");
    }

    private static void worldChangeFailureFailsClosed() {
        check(!PlayerMirrorCleanupCoordinator.mayApplyAfterWorldChangeRemoval(false),
                "world-change removal failure blocks incoming mirror update");

        check(PlayerMirrorCleanupCoordinator.mayApplyAfterWorldChangeRemoval(true),
                "world-change update may continue after successful old mirror removal");
    }

    public static void main(String[] args) {
        schedulingAndEmptyMirror();
        staleGenerationCannotReleaseBarrier();
        cleanupFailureRetries();
        leaseOwnership();
        heartbeatRace();
        heartbeatArrivingDuringCleanupRunsAfterIt();
        cleanupEligibility();
        worldChangeFailureFailsClosed();
        System.out.println("[PASS] PlayerMirrorLifecycleTest: "
                + assertions + " assertions");
    }
}
