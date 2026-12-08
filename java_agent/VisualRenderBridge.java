package com.jvmcombiner.agent;

import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

/**
 * N-7 / N-11 / N-12 / N-16: Render-thread isolated visual mirror & Mechanical GUI bridge.
 * IPC thread ONLY enqueues commands into a bounded ConcurrentLinkedQueue;
 * render state is mutated exclusively inside drainOnRenderThread().
 */
public final class VisualRenderBridge {
    public record RenderCommand(
        String kind,
        String entityId,
        double x,
        double y,
        double z,
        float yaw,
        float pitch,
        long version,
        String screenId,
        boolean guiOpen
    ) {}

    public static final class VisualMirrorPose {
        public double prevX, prevY, prevZ;
        public double currX, currY, currZ;
        public float prevYaw, currYaw;
        public long version;
    }

    private static final int MAX_QUEUE_SIZE = 2048;
    private final ConcurrentLinkedQueue<RenderCommand> renderQueue = new ConcurrentLinkedQueue<>();
    private final Map<String, VisualMirrorPose> visualMirrors = new ConcurrentHashMap<>();
    private final AtomicLong enqueuedCount = new AtomicLong(0);
    private final AtomicLong drainedCount = new AtomicLong(0);
    private final AtomicLong droppedBackpressure = new AtomicLong(0);
    private final AtomicLong driftReconciliations = new AtomicLong(0);
    private final AtomicLong worldSwitchPurges = new AtomicLong(0);
    private final AtomicBoolean ipcMutationViolation = new AtomicBoolean(false);
    private volatile String lastEnqueueThread = "";
    private volatile String lastDrainThread = "";
    private volatile String activeGuiScreenId = "";
    private volatile boolean mechanicalGuiOpen = false;
    private final ExecutorService renderExecutor = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "MC-RenderThread-Executor");
        t.setDaemon(true);
        return t;
    });

    public void enqueueFromIpc(RenderCommand cmd) {
        lastEnqueueThread = Thread.currentThread().getName();
        if (renderQueue.size() >= MAX_QUEUE_SIZE) {
            renderQueue.poll();
            droppedBackpressure.incrementAndGet();
        }
        renderQueue.offer(cmd);
        enqueuedCount.incrementAndGet();
    }

    public int drainOffIpcThread() {
        try {
            Future<Integer> fut = renderExecutor.submit(this::drainOnRenderThread);
            return fut.get(5, TimeUnit.SECONDS);
        } catch (Exception e) {
            return 0;
        }
    }

    public int clearOnWorldSwitch() {
        int clearedQueue = 0;
        while (renderQueue.poll() != null) {
            clearedQueue++;
        }
        int clearedMirrors = visualMirrors.size();
        visualMirrors.clear();
        activeGuiScreenId = "";
        mechanicalGuiOpen = false;
        worldSwitchPurges.incrementAndGet();
        return clearedQueue + clearedMirrors;
    }

    public int drainOnRenderThread() {
        String current = Thread.currentThread().getName();
        lastDrainThread = current;
        if (!lastEnqueueThread.isEmpty() && current.equals(lastEnqueueThread)) {
            ipcMutationViolation.set(true);
        }
        int processed = 0;
        RenderCommand cmd;
        while ((cmd = renderQueue.poll()) != null) {
            processed++;
            drainedCount.incrementAndGet();
            if ("visual_pose".equals(cmd.kind())) {
                VisualMirrorPose pose = visualMirrors.computeIfAbsent(cmd.entityId(), k -> new VisualMirrorPose());
                if (cmd.version() > pose.version) {
                    double dx = cmd.x() - pose.currX;
                    double dy = cmd.y() - pose.currY;
                    double dz = cmd.z() - pose.currZ;
                    boolean drifted = pose.version > 0 && (dx * dx + dy * dy + dz * dz) > 64.0;
                    if (drifted) {
                        driftReconciliations.incrementAndGet();
                        pose.prevX = cmd.x();
                        pose.prevY = cmd.y();
                        pose.prevZ = cmd.z();
                    } else {
                        pose.prevX = pose.currX;
                        pose.prevY = pose.currY;
                        pose.prevZ = pose.currZ;
                    }
                    pose.currX = cmd.x();
                    pose.currY = cmd.y();
                    pose.currZ = cmd.z();
                    pose.prevYaw = pose.currYaw;
                    pose.currYaw = cmd.yaw();
                    pose.version = cmd.version();
                }
            } else if ("mechanical_gui".equals(cmd.kind())) {
                this.activeGuiScreenId = cmd.screenId();
                this.mechanicalGuiOpen = cmd.guiOpen();
            }
        }
        return processed;
    }

    public int visualMirrorCount() {
        return visualMirrors.size();
    }

    public long getDrainedCount() {
        return drainedCount.get();
    }

    public long getDriftReconciliations() {
        return driftReconciliations.get();
    }

    public long getDroppedBackpressure() {
        return droppedBackpressure.get();
    }

    public boolean isIpcThreadIsolated() {
        return !ipcMutationViolation.get()
            && !lastDrainThread.isEmpty()
            && !lastDrainThread.equals(lastEnqueueThread);
    }

    public int queueDepth() {
        return renderQueue.size();
    }

    public long getWorldSwitchPurges() {
        return worldSwitchPurges.get();
    }

    public String getLastDrainThread() {
        return lastDrainThread;
    }

    public String getActiveGuiScreenId() {
        return activeGuiScreenId;
    }

    public boolean isMechanicalGuiOpen() {
        return mechanicalGuiOpen;
    }
}
