import java.util.concurrent.atomic.AtomicReference;

/**
 * Production lifecycle decisions for the NeoForge-side Fabric player mirror.
 *
 * This class deliberately contains no Minecraft types. All world/entity
 * mutation remains on the Minecraft client thread in BusAgent.
 */
final class PlayerMirrorCleanupCoordinator {
    private final AtomicReference<Object> pending = new AtomicReference<>();

    Object tryAcquire() {
        Object lease = new Object();
        return pending.compareAndSet(null, lease) ? lease : null;
    }

    void release(Object lease) {
        if (lease != null) {
            pending.compareAndSet(lease, null);
        }
    }

    boolean isPending() {
        return pending.get() != null;
    }

    static boolean shouldSchedule(
            boolean minecraftReady,
            boolean mirrorPresent,
            int condition) {
        if (!minecraftReady) {
            return false;
        }
        return mirrorPresent || condition == 2;
    }

    static boolean isEligible(
            long currentGeneration,
            long requestedGeneration,
            boolean connected,
            int condition,
            long lastReceiveAt,
            long expectedReceiveAt,
            long now,
            long timeoutMs) {
        if (currentGeneration != requestedGeneration) {
            return false;
        }

        switch (condition) {
            case 0:
                return !connected;
            case 1:
                return connected
                        && expectedReceiveAt > 0L
                        && lastReceiveAt == expectedReceiveAt
                        && now - expectedReceiveAt > timeoutMs;
            case 2:
                return connected;
            default:
                return false;
        }
    }

    static boolean shouldClearHeartbeat(
            boolean removed,
            long currentGeneration,
            long requestedGeneration,
            boolean connected,
            long lastReceiveAt,
            long expectedReceiveAt) {
        return removed
                && currentGeneration == requestedGeneration
                && connected
                && lastReceiveAt == expectedReceiveAt;
    }

    static boolean shouldReleaseReconnectBarrier(
            boolean removed,
            long currentGeneration,
            long requestedGeneration,
            boolean connected) {
        return removed
                && currentGeneration == requestedGeneration
                && connected;
    }

    static boolean mayApplyAfterWorldChangeRemoval(boolean removed) {
        return removed;
    }
}
