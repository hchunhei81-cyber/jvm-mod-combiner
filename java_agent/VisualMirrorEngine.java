package com.jvmcombiner.agent;

import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.atomic.AtomicLong;

/**
 * N-5..N-16: Visual Mirror, Entity Interpolation, State Reconciliation,
 * Mechanical GUI Bridge, and Render-Thread-Safe Command Queue.
 *
 * Threading Contract (N-12):
 * - IPC thread ONLY enqueues commands into `renderQueue`.
 * - Minecraft Render Thread drains `renderQueue` via `drainOnRenderThread()`.
 * - IPC thread NEVER mutates render/GUI state directly.
 */
public final class VisualMirrorEngine {
    public record Vec3Pose(double x, double y, double z, float yaw, float pitch) {}

    public static final class VisualMirrorState {
        public final String authoritativeEntityId;
        public final String mirrorEntityId;
        public final String sourceLoader;
        public long entityVersion;
        public Vec3Pose prevPose;
        public Vec3Pose currPose;
        public int hp;
        public int maxHp;

        public VisualMirrorState(
            String authoritativeEntityId,
            String mirrorEntityId,
            String sourceLoader,
            long entityVersion,
            Vec3Pose pose,
            int hp,
            int maxHp
        ) {
            this.authoritativeEntityId = authoritativeEntityId;
            this.mirrorEntityId = mirrorEntityId;
            this.sourceLoader = sourceLoader;
            this.entityVersion = entityVersion;
            this.prevPose = pose;
            this.currPose = pose;
            this.hp = hp;
            this.maxHp = maxHp;
        }
    }

    public record MechanicalGuiState(
        String screenId,
        boolean open,
        double logicalX,
        double logicalY,
        double logicalW,
        double logicalH,
        String targetWindowId
    ) {}

    private static final int MAX_QUEUE_DEPTH = 4096;

    private final Map<String, VisualMirrorState> mirrors = new ConcurrentHashMap<>();
    private final ConcurrentLinkedQueue<Runnable> renderQueue = new ConcurrentLinkedQueue<>();
    private final AtomicLong renderThreadId = new AtomicLong(-1L);
    private final AtomicLong reconciliationCount = new AtomicLong(0);
    private final AtomicLong droppedOverflowCommands = new AtomicLong(0);
    private volatile MechanicalGuiState activeGui =
        new MechanicalGuiState("none", false, 0, 0, 0, 0, "");

    public void bindRenderThread() {
        renderThreadId.set(Thread.currentThread().threadId());
    }

    /**
     * N-12: Called by IPC thread; never touches render state directly.
     */
    public boolean enqueueFromIpc(
        String authId,
        String mirrorId,
        String sourceLoader,
        long entityVersion,
        Vec3Pose nextPose,
        int hp,
        int maxHp
    ) {
        if (!"fabric".equals(sourceLoader)) {
            return false; // N-5/N-10: Reject non-Fabric authoritative state
        }
        if (renderQueue.size() >= MAX_QUEUE_DEPTH) {
            droppedOverflowCommands.incrementAndGet();
            return false;
        }
        renderQueue.offer(() -> applyOnRenderThread(
            authId, mirrorId, sourceLoader, entityVersion, nextPose, hp, maxHp
        ));
        return true;
    }

    public boolean enqueueGuiUpdateFromIpc(MechanicalGuiState gui) {
        if (renderQueue.size() >= MAX_QUEUE_DEPTH) {
            droppedOverflowCommands.incrementAndGet();
            return false;
        }
        renderQueue.offer(() -> {
            this.activeGui = gui;
        });
        return true;
    }

    /**
     * N-11 / N-12: Executed strictly on the bound Minecraft Render Thread.
     */
    public int drainOnRenderThread() {
        long expected = renderThreadId.get();
        if (expected >= 0 && Thread.currentThread().threadId() != expected) {
            throw new IllegalStateException("drainOnRenderThread called off render thread");
        }
        int executed = 0;
        Runnable task;
        while ((task = renderQueue.poll()) != null) {
            task.run();
            executed++;
        }
        return executed;
    }

    private void applyOnRenderThread(
        String authId,
        String mirrorId,
        String sourceLoader,
        long entityVersion,
        Vec3Pose nextPose,
        int hp,
        int maxHp
    ) {
        VisualMirrorState existing = mirrors.get(authId);
        if (existing == null) {
            mirrors.put(
                authId,
                new VisualMirrorState(authId, mirrorId, sourceLoader, entityVersion, nextPose, hp, maxHp)
            );
            return;
        }
        if (entityVersion <= existing.entityVersion) {
            return; // Ignore stale or duplicate entity version
        }
        double dx = nextPose.x() - existing.currPose.x();
        double dy = nextPose.y() - existing.currPose.y();
        double dz = nextPose.z() - existing.currPose.z();
        double distSq = dx * dx + dy * dy + dz * dz;
        if (distSq > 64.0 || existing.hp != hp) {
            // N-10: Drift > 8 blocks or HP mismatch -> snap & record reconciliation
            existing.prevPose = nextPose;
            reconciliationCount.incrementAndGet();
        } else {
            existing.prevPose = existing.currPose;
        }
        existing.currPose = nextPose;
        existing.hp = hp;
        existing.maxHp = maxHp;
        existing.entityVersion = entityVersion;
    }

    /**
     * N-7: Linear position + shortest-arc yaw interpolation for smooth mirror rendering.
     */
    public Vec3Pose interpolate(String authId, double alpha) {
        VisualMirrorState s = mirrors.get(authId);
        if (s == null) {
            return null;
        }
        double a = Math.max(0.0, Math.min(1.0, alpha));
        double x = s.prevPose.x() + (s.currPose.x() - s.prevPose.x()) * a;
        double y = s.prevPose.y() + (s.currPose.y() - s.prevPose.y()) * a;
        double z = s.prevPose.z() + (s.currPose.z() - s.prevPose.z()) * a;
        float yawDiff = wrapDegrees(s.currPose.yaw() - s.prevPose.yaw());
        float yaw = s.prevPose.yaw() + yawDiff * (float) a;
        float pitch = s.prevPose.pitch() + (s.currPose.pitch() - s.prevPose.pitch()) * (float) a;
        return new Vec3Pose(x, y, z, yaw, pitch);
    }

    public List<String> removeMissingMirrors(List<String> authoritativeIds) {
        List<String> removed = new ArrayList<>();
        for (String key : new ArrayList<>(mirrors.keySet())) {
            if (!authoritativeIds.contains(key)) {
                mirrors.remove(key);
                removed.add(key);
            }
        }
        return removed;
    }

    public int mirrorCount() {
        return mirrors.size();
    }

    public long getReconciliationCount() {
        return reconciliationCount.get();
    }

    public long getDroppedOverflowCommands() {
        return droppedOverflowCommands.get();
    }

    public MechanicalGuiState getActiveGui() {
        return activeGui;
    }

    private static float wrapDegrees(float deg) {
        float d = deg % 360.0f;
        if (d >= 180.0f) d -= 360.0f;
        if (d < -180.0f) d += 360.0f;
        return d;
    }
}
