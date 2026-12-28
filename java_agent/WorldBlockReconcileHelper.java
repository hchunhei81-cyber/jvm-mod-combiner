package com.jvmcombiner.agent;

import java.nio.channels.SocketChannel;
import java.util.Map;
import java.util.function.LongSupplier;

/**
 * Throttled world-entry block reconciliation helper for CombinerBusAgent.
 *
 * When Fabric enters a world (or re-enters after player_leave, disconnect, or
 * authority_epoch change), this helper performs a one-shot, multi-tick scan of
 * blocks near the player. It skips void_air and unchanged air, prioritizes
 * non-air and stateful/two-block blocks (such as beds and doors), re-emits
 * block_sync for missing or mismatched entries, and logs a clear summary.
 */
final class WorldBlockReconcileHelper {
    static final int DEFAULT_RADIUS_XZ = 3;
    static final int DEFAULT_DY_MIN = -1;
    static final int DEFAULT_DY_MAX = 3;
    static final int DEFAULT_MAX_CHECKS_PER_TICK = 32;
    static final int DEFAULT_MAX_EMITS_PER_TICK = 12;

    private static boolean worldEntryCheckDone = false;
    private static boolean scanInProgress = false;
    private static long lastEpoch = -1L;

    // Anchor player position captured when the world-entry scan starts.
    private static int originX;
    private static int originY;
    private static int originZ;
    private static int cursorIndex;
    private static int totalVolume;

    // Per-scan counters for summary logging.
    private static int checkedCount;
    private static int skippedCount;
    private static int repairedCount;
    private static int priorityCount;

    private WorldBlockReconcileHelper() {}

    @FunctionalInterface
    interface BlockSnapshotReader {
        /** Returns {blockId, props} for (x, y, z), or null if unavailable. */
        String[] read(int x, int y, int z);
    }

    @FunctionalInterface
    interface BlockSyncEmitter {
        /** Emits a block_sync message for (x, y, z, blockId, props, seq). */
        void emit(int x, int y, int z, String blockId, String props, long seq);
    }

    static synchronized void reset(String reason) {
        if (worldEntryCheckDone || scanInProgress || checkedCount > 0 || repairedCount > 0) {
            CombinerBusAgent.agentLog(
                "[CombinerBusAgent][BlockReconcile] Reset state (reason=" + reason
                    + " prevDone=" + worldEntryCheckDone
                    + " inProgress=" + scanInProgress + ")"
            );
        }
        worldEntryCheckDone = false;
        scanInProgress = false;
        originX = 0;
        originY = 0;
        originZ = 0;
        cursorIndex = 0;
        totalVolume = 0;
        checkedCount = 0;
        skippedCount = 0;
        repairedCount = 0;
        priorityCount = 0;
    }

    static synchronized void onEpochObserved(long epoch) {
        if (lastEpoch != -1L && epoch != lastEpoch) {
            reset("authority_epoch_change:" + lastEpoch + "->" + epoch);
        }
        lastEpoch = epoch;
    }

    static synchronized boolean isWorldEntryCheckDone() {
        return worldEntryCheckDone;
    }

    static synchronized boolean isScanInProgress() {
        return scanInProgress;
    }

    /**
     * Entry point called from CombinerBusAgent.sampleAndSendFabricItemAndBlock.
     * Uses reflection to read block states around the player and emits block_sync
     * through the provided SocketChannel.
     */
    static void tickFabricReconcile(
        SocketChannel ch,
        String sessionId,
        long epoch,
        Object level,
        Object blockReg,
        Object blockPos,
        Map<String, String> blockCache,
        LongSupplier seqSupplier
    ) {
        if (ch == null || level == null || blockReg == null || blockPos == null || blockCache == null) {
            return;
        }
        onEpochObserved(epoch);
        if (worldEntryCheckDone) {
            return;
        }

        int px = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(blockPos, "getX", "method_10263"));
        int py = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(blockPos, "getY", "method_10264"));
        int pz = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(blockPos, "getZ", "method_10260"));

        final java.lang.reflect.Constructor<?> bpCtor;
        try {
            bpCtor = blockPos.getClass().getConstructor(int.class, int.class, int.class);
        } catch (Throwable ignored) {
            return;
        }

        BlockSnapshotReader reader = (x, y, z) -> {
            try {
                Object cpos = bpCtor.newInstance(x, y, z);
                Object cstate = CombinerBusAgent.invokeOneArg(level, cpos, "getBlockState", "method_8320");
                if (cstate == null) {
                    return null;
                }
                Object cblock = CombinerBusAgent.invokeNoArg(cstate, "getBlock", "method_26204");
                String cid = CombinerBusAgent.resolveRegistryKey(blockReg, cblock, "minecraft:air");
                String cprops = CombinerBusAgent.serializeBlockStateProps(cstate);
                return new String[] { cid, cprops };
            } catch (Throwable ignored) {
                return null;
            }
        };

        BlockSyncEmitter emitter = (x, y, z, blockId, props, seq) -> {
            String msg = String.format(
                "{\"type\":\"block_sync\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"bx\":%d,\"by\":%d,\"bz\":%d,\"block_id\":\"%s\",\"props\":\"%s\",\"seq\":%d}\n",
                CombinerBusAgent.escapeJson(sessionId),
                epoch,
                x, y, z,
                CombinerBusAgent.escapeJson(blockId),
                CombinerBusAgent.escapeJson(props),
                seq
            );
            try {
                CombinerBusAgent.writeLine(ch, msg);
            } catch (java.io.IOException ignored) {
            }
        };

        stepScan(
            px, py, pz,
            DEFAULT_RADIUS_XZ, DEFAULT_DY_MIN, DEFAULT_DY_MAX,
            DEFAULT_MAX_CHECKS_PER_TICK, DEFAULT_MAX_EMITS_PER_TICK,
            blockCache, reader, emitter, seqSupplier
        );
    }

    /**
     * Advances the throttled world-entry scan by up to maxChecksPerTick positions
     * and maxEmitsPerTick emissions. Exposed as package-private for self-testing.
     */
    static synchronized boolean stepScan(
        int px, int py, int pz,
        int radiusXZ, int dyMin, int dyMax,
        int maxChecksPerTick, int maxEmitsPerTick,
        Map<String, String> blockCache,
        BlockSnapshotReader reader,
        BlockSyncEmitter emitter,
        LongSupplier seqSupplier
    ) {
        if (worldEntryCheckDone) {
            return true;
        }
        int spanXZ = radiusXZ * 2 + 1;
        int spanY = (dyMax - dyMin) + 1;
        if (!scanInProgress) {
            scanInProgress = true;
            originX = px;
            originY = py;
            originZ = pz;
            cursorIndex = 0;
            totalVolume = spanXZ * spanY * spanXZ;
            checkedCount = 0;
            skippedCount = 0;
            repairedCount = 0;
            priorityCount = 0;
            CombinerBusAgent.agentLog(
                "[CombinerBusAgent][BlockReconcile] Starting world-entry scan at ("
                    + originX + "," + originY + "," + originZ + ") volume=" + totalVolume
                    + " checksPerTick=" + maxChecksPerTick
            );
        }

        int checksThisTick = 0;
        int emitsThisTick = 0;
        while (cursorIndex < totalVolume
                && checksThisTick < maxChecksPerTick
                && emitsThisTick < maxEmitsPerTick) {
            int idx = cursorIndex++;
            int dz = (idx % spanXZ) - radiusXZ;
            int dy = ((idx / spanXZ) % spanY) + dyMin;
            int dx = (idx / (spanXZ * spanY)) - radiusXZ;

            int cx = originX + dx;
            int cy = originY + dy;
            int cz = originZ + dz;

            checksThisTick++;
            String[] snap = reader.read(cx, cy, cz);
            if (snap == null || snap.length < 2 || snap[0] == null || snap[0].isEmpty()) {
                skippedCount++;
                continue;
            }
            String blockId = snap[0];
            String props = snap[1] == null ? "" : snap[1];

            if ("minecraft:void_air".equals(blockId)) {
                skippedCount++;
                continue;
            }

            String ckey = cx + "," + cy + "," + cz;
            String prev = blockCache.get(ckey);
            boolean isAir = isAirBlock(blockId);
            if (isAir && (prev == null || isAirFull(prev))) {
                blockCache.putIfAbsent(ckey, blockId);
                skippedCount++;
                continue;
            }

            checkedCount++;
            String full = props.isEmpty() ? blockId : (blockId + "[" + props + "]");
            boolean isPriority = isPriorityBlock(blockId, props);
            if (isPriority) {
                priorityCount++;
            }

            // During the one-shot world-entry reconcile scan, always emit block_sync for
            // every non-air block even if the regular 5x4x5 diff loop already pre-populated
            // fabricBlockCache with the same value on an earlier tick.
            // Air blocks are only emitted when clearing a previously non-air cached entry.
            boolean needsSync = !isAir || (prev != null && !isAirFull(prev));
            if (needsSync) {
                blockCache.put(ckey, full);
                long seq = seqSupplier.getAsLong();
                emitter.emit(cx, cy, cz, blockId, props, seq);
                repairedCount++;
                emitsThisTick++;
            }
        }

        if (cursorIndex >= totalVolume) {
            scanInProgress = false;
            worldEntryCheckDone = true;
            CombinerBusAgent.agentLog(
                "[CombinerBusAgent][BlockReconcile] World-entry scan complete: checked=" + checkedCount
                    + " skipped=" + skippedCount
                    + " repaired=" + repairedCount
                    + " priority=" + priorityCount
                    + " origin=(" + originX + "," + originY + "," + originZ + ")"
            );
            return true;
        }
        return false;
    }

    static boolean isAirBlock(String blockId) {
        return "minecraft:air".equals(blockId) || "minecraft:cave_air".equals(blockId);
    }

    static boolean isAirFull(String full) {
        return "minecraft:air".equals(full)
            || "minecraft:cave_air".equals(full)
            || full.startsWith("minecraft:air[")
            || full.startsWith("minecraft:cave_air[");
    }

    static boolean isPriorityBlock(String blockId, String props) {
        if (blockId != null) {
            if (blockId.endsWith("_bed") || blockId.endsWith("_door")) {
                return true;
            }
        }
        if (props != null && !props.isEmpty()) {
            return props.contains("half=")
                || props.contains("part=")
                || props.contains("facing=")
                || props.contains("open=")
                || props.contains("hinge=")
                || props.contains("occupied=");
        }
        return false;
    }

    public static void main(String[] args) {
        java.util.Map<String, String> cache = new java.util.HashMap<>();
        java.util.List<String> emitted = new java.util.ArrayList<>();
        java.util.concurrent.atomic.AtomicLong seq = new java.util.concurrent.atomic.AtomicLong(0L);

        // Pre-populate a mismatched door in cache.
        cache.put("0,0,0", "minecraft:oak_door[facing=north,half=lower,open=false]");

        BlockSnapshotReader reader = (x, y, z) -> {
            if (x == 0 && y == 0 && z == 0) {
                return new String[] { "minecraft:oak_door", "facing=north,half=lower,open=true" };
            }
            if (x == 0 && y == 1 && z == 0) {
                return new String[] { "minecraft:red_bed", "facing=east,part=head" };
            }
            if (x == 1 && y == 0 && z == 0) {
                return new String[] { "minecraft:void_air", "" };
            }
            return new String[] { "minecraft:air", "" };
        };
        BlockSyncEmitter emitter = (x, y, z, id, props, s) ->
            emitted.add(x + "," + y + "," + z + ":" + id + "[" + props + "]#" + s);

        reset("self_test_init");
        onEpochObserved(1L);
        int ticks = 0;
        boolean done = false;
        while (!done && ticks < 20) {
            done = stepScan(0, 0, 0, 1, 0, 1, 5, 4, cache, reader, emitter, seq::incrementAndGet);
            ticks++;
        }
        if (!done || !isWorldEntryCheckDone()) {
            throw new AssertionError("Expected scan to finish");
        }
        if (ticks < 2) {
            throw new AssertionError("Expected throttled multi-tick scan, got ticks=" + ticks);
        }
        if (emitted.size() != 2) {
            throw new AssertionError("Expected 2 repaired blocks (door + bed), got " + emitted);
        }
        if (priorityCount != 2) {
            throw new AssertionError("Expected priorityCount=2, got " + priorityCount);
        }

        // Calling again when done should be a no-op.
        boolean again = stepScan(0, 0, 0, 1, 0, 1, 5, 4, cache, reader, emitter, seq::incrementAndGet);
        if (!again || emitted.size() != 2) {
            throw new AssertionError("Expected completed scan to be a no-op");
        }

        // Epoch change must reset worldEntryCheckDone.
        onEpochObserved(2L);
        if (isWorldEntryCheckDone()) {
            throw new AssertionError("Expected epoch change to reset worldEntryCheckDone");
        }

        // Even if the regular 5x4x5 loop pre-populated fabricBlockCache with identical
        // non-air values before our scan reached them, world-entry reconcile must still
        // emit block_sync for those beds/doors so NeoForge stays aligned.
        emitted.clear();
        cache.clear();
        cache.put("0,0,0", "minecraft:oak_door[facing=north,half=lower,open=true]");
        cache.put("0,1,0", "minecraft:red_bed[facing=east,part=head]");
        ticks = 0;
        done = false;
        while (!done && ticks < 20) {
            done = stepScan(0, 0, 0, 1, 0, 1, 5, 4, cache, reader, emitter, seq::incrementAndGet);
            ticks++;
        }
        if (!done || emitted.size() != 2) {
            throw new AssertionError("Expected pre-populated cache to still emit 2 non-air blocks, got " + emitted);
        }

        System.out.println("WorldBlockReconcileHelper self-test PASS (ticks=" + ticks + ", emitted=" + emitted.size() + ")");
    }
}
