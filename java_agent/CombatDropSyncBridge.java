package com.jvmcombiner.agent;

import java.nio.channels.SocketChannel;
import java.util.Locale;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Stage 15: MC 1.21.4 Ground Drop & Combat Settlement Java Bridge.
 *
 * Mirrors the protocol contract in {@code src/combat_drop_sync.rs}:
 * - Authoritative (Fabric): samples ItemEntity spawn/update/despawn snapshots
 *   on the main thread and handles {@code drop_pickup_intent} arbitration with
 *   strictly monotonic non-zero {@code seq} numbers.
 * - Mirror (NeoForge): tracks active drops with tombstones to prevent duplicate
 *   spawns or pickups, and uses negative entity IDs for mirror ItemEntity rendering.
 *
 * High-risk cross-process attack execution remains disabled by default
 * ({@link #REAL_CROSS_PROCESS_ATTACK_EXEC_ENABLED} == false).
 */
public final class CombatDropSyncBridge {
    private CombatDropSyncBridge() {}

    public static final boolean REAL_CROSS_PROCESS_ATTACK_EXEC_ENABLED = false;
    public static final double MAX_ATTACK_REACH = 4.5;
    public static final long MIN_ATTACK_COOLDOWN_MS = 250L;
    public static final double PICKUP_INTENT_RADIUS = 1.75;
    public static final long PICKUP_INTENT_COOLDOWN_MS = 400L;
    public static final int MAX_REMOVED_DROP_IDS = 2048;
    public static final int MAX_PICKUP_INTENT_TIMESTAMPS = 2048;
    public static final int MAX_ATTACK_TIMESTAMPS = 2048;

    public static final String MC_ITEM_ENTITY_CLASS = "net.minecraft.world.entity.item.ItemEntity";
    public static final String MC_ITEM_ENTITY_INTERMEDIARY = "net.minecraft.class_1542";
    public static final String MC_LIVING_ENTITY_CLASS = "net.minecraft.world.entity.LivingEntity";

    private static final AtomicLong dropSeq = new AtomicLong(0L);
    private static final AtomicLong currentEpoch = new AtomicLong(0L);
    private static final AtomicLong lastAppliedDropSeq = new AtomicLong(0L);
    private static final AtomicInteger nextMirrorEntityId = new AtomicInteger(-2_000_001);
    private static final AtomicBoolean fabricSampleInFlight = new AtomicBoolean(false);

    private static final Object dropStateLock = new Object();
    private static final Set<String> activeDropIds = ConcurrentHashMap.newKeySet();
    private static final java.util.LinkedHashSet<String> removedDropIds = new java.util.LinkedHashSet<>();
    private static final ConcurrentHashMap<String, Integer> mirrorEntityIds = new ConcurrentHashMap<>();
    private static final ConcurrentHashMap<String, String> cachedDropItemIds = new ConcurrentHashMap<>();
    private static final ConcurrentHashMap<String, Integer> cachedDropCounts = new ConcurrentHashMap<>();
    private static final ConcurrentHashMap<String, String> cachedDropSignatures = new ConcurrentHashMap<>();
    private static final ConcurrentHashMap<String, Long> lastPickupIntentMs = new ConcurrentHashMap<>();
    private static final ConcurrentHashMap<String, Long> lastAttackMsByAttacker = new ConcurrentHashMap<>();

    public static long nextDropSeq() {
        return dropSeq.incrementAndGet();
    }

    public static int allocateMirrorEntityId(String dropId) {
        synchronized (dropStateLock) {
            return mirrorEntityIds.computeIfAbsent(dropId, ignored -> nextMirrorEntityId.getAndDecrement());
        }
    }

    public static void reset() {
        java.util.List<Integer> toRemove;
        synchronized (dropStateLock) {
            currentEpoch.set(0L);
            lastAppliedDropSeq.set(0L);
            fabricSampleInFlight.set(false);
            toRemove = new java.util.ArrayList<>(mirrorEntityIds.values());
            activeDropIds.clear();
            removedDropIds.clear();
            mirrorEntityIds.clear();
            cachedDropItemIds.clear();
            cachedDropCounts.clear();
            cachedDropSignatures.clear();
            lastPickupIntentMs.clear();
            lastAttackMsByAttacker.clear();
        }
        for (Integer mirrorId : toRemove) {
            if (mirrorId != null) {
                scheduleNeoForgeMirrorRemove(mirrorId);
            }
        }
    }

    private static void addRemovedDropIdLocked(String dropId) {
        if (dropId == null || dropId.isBlank()) {
            return;
        }
        removedDropIds.remove(dropId);
        removedDropIds.add(dropId);
        while (removedDropIds.size() > MAX_REMOVED_DROP_IDS) {
            java.util.Iterator<String> it = removedDropIds.iterator();
            if (!it.hasNext()) break;
            it.next();
            it.remove();
        }
    }

    private static void putBoundedTimestamp(ConcurrentHashMap<String, Long> map, String key, long nowMs, long staleAfterMs, int maxEntries) {
        if (map.size() >= maxEntries) {
            long cutoff = nowMs - staleAfterMs;
            map.entrySet().removeIf(entry -> entry.getValue() < cutoff);
            if (map.size() >= maxEntries) {
                java.util.Iterator<String> it = map.keySet().iterator();
                int toRemove = map.size() - maxEntries + 1;
                while (it.hasNext() && toRemove > 0) {
                    it.next();
                    it.remove();
                    toRemove--;
                }
            }
        }
        map.put(key, nowMs);
    }

    public static boolean recordDropSpawn(String dropId, long epoch, long seq) {
        if (dropId == null || dropId.isBlank() || seq <= 0L) {
            return false;
        }
        synchronized (dropStateLock) {
            if (removedDropIds.contains(dropId)) {
                return false;
            }
            if (!advanceEpochAndSeq(epoch, seq)) {
                return false;
            }
            activeDropIds.add(dropId);
            return true;
        }
    }

    public static boolean recordDropUpdate(String dropId, long epoch, long seq) {
        if (dropId == null || dropId.isBlank() || seq <= 0L) {
            return false;
        }
        synchronized (dropStateLock) {
            if (removedDropIds.contains(dropId)) {
                return false;
            }
            if (!advanceEpochAndSeq(epoch, seq)) {
                return false;
            }
            activeDropIds.add(dropId);
            return true;
        }
    }

    public static boolean recordDropDespawn(String dropId, long epoch, long seq) {
        if (dropId == null || dropId.isBlank() || seq <= 0L) {
            return false;
        }
        Integer removedMirrorId;
        synchronized (dropStateLock) {
            if (!advanceEpochAndSeq(epoch, seq)) {
                return false;
            }
            activeDropIds.remove(dropId);
            removedMirrorId = mirrorEntityIds.remove(dropId);
            addRemovedDropIdLocked(dropId);
        }
        if (removedMirrorId != null) {
            scheduleNeoForgeMirrorRemove(removedMirrorId);
        }
        return true;
    }

    public static void handleDropPickupAck(String dropId, boolean accepted) {
        if (accepted && dropId != null && !dropId.isBlank()) {
            Integer removedMirrorId;
            synchronized (dropStateLock) {
                activeDropIds.remove(dropId);
                removedMirrorId = mirrorEntityIds.remove(dropId);
                addRemovedDropIdLocked(dropId);
            }
            if (removedMirrorId != null) {
                scheduleNeoForgeMirrorRemove(removedMirrorId);
            }
        }
    }

    public static boolean canSendPickupIntent(String dropId, long nowMs) {
        if (dropId == null || dropId.isBlank()) {
            return false;
        }
        synchronized (dropStateLock) {
            if (!activeDropIds.contains(dropId) || removedDropIds.contains(dropId)) {
                return false;
            }
            Long prev = lastPickupIntentMs.get(dropId);
            if (prev != null && (nowMs - prev) < PICKUP_INTENT_COOLDOWN_MS) {
                return false;
            }
            putBoundedTimestamp(lastPickupIntentMs, dropId, nowMs, PICKUP_INTENT_COOLDOWN_MS * 4L, MAX_PICKUP_INTENT_TIMESTAMPS);
            return true;
        }
    }

    public static boolean isDropActive(String dropId) {
        synchronized (dropStateLock) {
            return dropId != null && activeDropIds.contains(dropId);
        }
    }

    public static boolean isDropTombstoned(String dropId) {
        synchronized (dropStateLock) {
            return dropId != null && removedDropIds.contains(dropId);
        }
    }

    private static boolean advanceEpochAndSeq(long epoch, long seq) {
        long curEpoch = currentEpoch.get();
        if (epoch < curEpoch) {
            return false;
        }
        if (epoch > curEpoch) {
            currentEpoch.set(epoch);
            lastAppliedDropSeq.set(seq);
            for (Integer mid : mirrorEntityIds.values()) {
                scheduleNeoForgeMirrorRemove(mid);
            }
            activeDropIds.clear();
            mirrorEntityIds.clear();
            removedDropIds.clear();
            lastPickupIntentMs.clear();
            return true;
        }
        long last = lastAppliedDropSeq.get();
        if (seq <= last) {
            return false;
        }
        lastAppliedDropSeq.set(seq);
        return true;
    }

    public static void sampleFabricDrops(SocketChannel ch, String sessionId, long epoch) {
        if (ch == null || !fabricSampleInFlight.compareAndSet(false, true)) {
            return;
        }
        try {
            Class<?> mcClass = CombinerBusAgent.findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) {
                fabricSampleInFlight.set(false);
                return;
            }
            Object mc = CombinerBusAgent.invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) {
                fabricSampleInFlight.set(false);
                return;
            }
            Runnable task = () -> {
                try {
                    Object player = CombinerBusAgent.getFieldValue(mc, "player", "field_1724");
                    Object level = CombinerBusAgent.getFieldValue(mc, "level", "field_1687");
                    if (player == null || level == null) return;
                    Class<?> itemEntityClass = CombinerBusAgent.findLoadedClass(MC_ITEM_ENTITY_CLASS, MC_ITEM_ENTITY_INTERMEDIARY);
                    if (itemEntityClass == null) return;
                    Object entitiesObj = CombinerBusAgent.invokeNoArg(level, "entitiesForRendering", "method_18112");
                    if (!(entitiesObj instanceof Iterable<?> entities)) return;

                    double px = CombinerBusAgent.toDouble(CombinerBusAgent.invokeNoArg(player, "getX", "method_23317"));
                    double py = CombinerBusAgent.toDouble(CombinerBusAgent.invokeNoArg(player, "getY", "method_23318"));
                    double pz = CombinerBusAgent.toDouble(CombinerBusAgent.invokeNoArg(player, "getZ", "method_23321"));

                    Set<String> seen = ConcurrentHashMap.newKeySet();
                    for (Object ent : entities) {
                        if (ent == null || !itemEntityClass.isInstance(ent)) continue;
                        double x = CombinerBusAgent.toDouble(CombinerBusAgent.invokeNoArg(ent, "getX", "method_23317"));
                        double y = CombinerBusAgent.toDouble(CombinerBusAgent.invokeNoArg(ent, "getY", "method_23318"));
                        double z = CombinerBusAgent.toDouble(CombinerBusAgent.invokeNoArg(ent, "getZ", "method_23321"));
                        double dx = x - px, dy = y - py, dz = z - pz;
                        if (dx * dx + dy * dy + dz * dz > 32.0 * 32.0) continue;

                        Object uuidObj = CombinerBusAgent.invokeNoArg(ent, "getStringUUID", "method_5845");
                        String dropId = uuidObj != null ? String.valueOf(uuidObj) : "";
                        if (dropId.isEmpty()) continue;
                        seen.add(dropId);

                        Object stack = CombinerBusAgent.invokeNoArg(ent, "getItem", "method_6983");
                        if (stack == null) continue;
                        int count = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(stack, "getCount", "method_7947"));
                        if (count <= 0) continue;
                        String itemId = "minecraft:air";
                        Class<?> regClass = CombinerBusAgent.findLoadedClass(
                            "net.minecraft.core.registries.BuiltInRegistries",
                            "net.minecraft.class_7923"
                        );
                        Object itemReg = regClass != null ? CombinerBusAgent.getStaticField(regClass, "ITEM", "field_41178") : null;
                        if (itemReg != null) {
                            String resolved = CombinerBusAgent.resolveStackItemId(itemReg, stack);
                            if (resolved != null && !resolved.isEmpty()) {
                                itemId = resolved;
                            }
                        } else {
                            Object itemObj = CombinerBusAgent.invokeNoArg(stack, "getItem", "method_7909");
                            if (itemObj != null) {
                                itemId = String.valueOf(itemObj);
                            }
                        }
                        String signature = String.format(Locale.ROOT, "%.2f,%.2f,%.2f,%d,%s", x, y, z, count, itemId);
                        String prevSig;
                        boolean isNew;
                        synchronized (dropStateLock) {
                            prevSig = cachedDropSignatures.put(dropId, signature);
                            isNew = activeDropIds.add(dropId);
                            removedDropIds.remove(dropId);
                            cachedDropItemIds.put(dropId, itemId);
                            cachedDropCounts.put(dropId, count);
                        }
                        if (!isNew && signature.equals(prevSig)) {
                            continue;
                        }
                        Object vel = CombinerBusAgent.invokeNoArg(ent, "getDeltaMovement", "method_18798");
                        double vx = vel != null ? CombinerBusAgent.toDouble(CombinerBusAgent.getFieldValue(vel, "x", "field_1352")) : 0.0;
                        double vy = vel != null ? CombinerBusAgent.toDouble(CombinerBusAgent.getFieldValue(vel, "y", "field_1351")) : 0.0;
                        double vz = vel != null ? CombinerBusAgent.toDouble(CombinerBusAgent.getFieldValue(vel, "z", "field_1350")) : 0.0;

                        long seq = nextDropSeq();
                        String msg = isNew
                            ? buildDropSpawnJson(sessionId, dropId, itemId, count, x, y, z, vx, vy, vz, epoch, seq)
                            : buildDropUpdateJson(sessionId, dropId, itemId, count, x, y, z, vx, vy, vz, epoch, seq);
                        try {
                            CombinerBusAgent.writeLine(ch, msg);
                        } catch (java.io.IOException e) {
                            CombinerBusAgent.agentLog("[CombatDropSyncBridge] failed to send drop msg: " + e.getMessage());
                        }
                    }

                    String[] existingIds;
                    synchronized (dropStateLock) {
                        existingIds = activeDropIds.toArray(new String[0]);
                    }
                    for (String existing : existingIds) {
                        if (!seen.contains(existing)) {
                            synchronized (dropStateLock) {
                                activeDropIds.remove(existing);
                                cachedDropItemIds.remove(existing);
                                cachedDropCounts.remove(existing);
                                cachedDropSignatures.remove(existing);
                                addRemovedDropIdLocked(existing);
                            }
                            long seq = nextDropSeq();
                            try {
                                CombinerBusAgent.writeLine(ch, buildDropDespawnJson(sessionId, existing, epoch, seq));
                            } catch (java.io.IOException e) {
                                CombinerBusAgent.agentLog("[CombatDropSyncBridge] failed to send drop_despawn: " + e.getMessage());
                            }
                        }
                    }
                } catch (Throwable t) {
                    CombinerBusAgent.agentLog("[CombatDropSyncBridge] Fabric drop sample error: " + t);
                } finally {
                    fabricSampleInFlight.set(false);
                }
            };
            Object dispatched = CombinerBusAgent.invokeOneArg(mc, task, "execute", "method_40000");
            if (dispatched == null) {
                fabricSampleInFlight.set(false);
            }
        } catch (Throwable t) {
            fabricSampleInFlight.set(false);
        }
    }

    /**
     * Handles Fabric-side inbound drop_pickup_intent arbitration and schedules entity discard.
     */
    public static void handleFabricInbound(SocketChannel ch, String inbound, String sessionId, long epoch) {
        if (ch == null || inbound == null || !inbound.contains("\"type\":\"drop_pickup_intent\"")) {
            return;
        }
        String dropId = extractJsonString(inbound, "drop_id");
        String claimant = extractJsonString(inbound, "claimant");
        if (claimant.isEmpty()) {
            claimant = "neoforge";
        }
        // Fabric is the sole pickup authority; NeoForge's mirrored player stands at the
        // exact same coordinates as Fabric's player, so proximity-based drop_pickup_intent
        // from NeoForge would immediately discard newly dropped items on BOTH sides.
        // Refuse mirror-side pickup claims here and let Fabric's real pickup drive drop_despawn.
        boolean accepted = false;
        String itemId = "";
        int count = 0;
        String ack = buildDropPickupAckJson(
            sessionId,
            dropId,
            itemId,
            count,
            claimant,
            epoch,
            accepted,
            "fabric_authority_only"
        );
        try {
            CombinerBusAgent.writeLine(ch, ack);
        } catch (java.io.IOException e) {
            CombinerBusAgent.agentLog("[CombatDropSyncBridge] failed to send drop_pickup_ack: " + e.getMessage());
        }
    }

    private static void scheduleFabricDropDiscard(String dropId) {
        try {
            Class<?> mcClass = CombinerBusAgent.findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = CombinerBusAgent.invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;
            Runnable discardTask = () -> {
                try {
                    Object level = CombinerBusAgent.getFieldValue(mc, "level", "field_1687");
                    if (level == null) return;
                    Object entitiesObj = CombinerBusAgent.invokeNoArg(level, "entitiesForRendering", "method_18112");
                    if (!(entitiesObj instanceof Iterable<?> entities)) return;
                    for (Object ent : entities) {
                        if (ent == null) continue;
                        Object uuidObj = CombinerBusAgent.invokeNoArg(ent, "getStringUUID", "method_5845");
                        if (dropId.equals(String.valueOf(uuidObj))) {
                            CombinerBusAgent.invokeNoArg(ent, "discard", "method_31472");
                            break;
                        }
                    }
                } catch (Throwable ignored) {
                }
            };
            CombinerBusAgent.invokeOneArg(mc, discardTask, "execute", "method_40000");

            // Also discard on the integrated ServerLevel in singleplayer to prevent duplicate pickup.
            Object server = CombinerBusAgent.invokeNoArg(mc, "getSingleplayerServer", "method_1576");
            if (server != null) {
                java.util.UUID parsedUuid;
                try {
                    parsedUuid = java.util.UUID.fromString(dropId);
                } catch (IllegalArgumentException ignored) {
                    return;
                }
                final java.util.UUID targetUuid = parsedUuid;
                Runnable serverTask = () -> {
                    try {
                        Object playerList = CombinerBusAgent.invokeNoArg(server, "getPlayerList", "method_3760");
                        if (playerList == null) return;
                        Object playersObj = CombinerBusAgent.invokeNoArg(playerList, "getPlayers", "method_14571");
                        if (!(playersObj instanceof Iterable<?> players)) return;
                        for (Object sp : players) {
                            if (sp == null) continue;
                            Object serverLevel = CombinerBusAgent.invokeNoArg(sp, "serverLevel", "method_51469");
                            if (serverLevel == null) continue;
                            Object serverEnt = CombinerBusAgent.invokeOneArg(serverLevel, targetUuid, "getEntity", "method_14190");
                            if (serverEnt != null) {
                                CombinerBusAgent.invokeNoArg(serverEnt, "discard", "method_31472");
                                return;
                            }
                        }
                    } catch (Throwable ignored) {
                    }
                };
                CombinerBusAgent.invokeOneArg(server, serverTask, "execute", "method_18854");
            }
        } catch (Throwable ignored) {
        }
    }

    /**
     * Handles NeoForge-side inbound drop_spawn / drop_update / drop_despawn / drop_pickup_ack messages.
     */
    public static void handleNeoForgeInbound(SocketChannel ch, String inbound, String sessionId, long epochFallback) {
        if (inbound == null) {
            return;
        }
        String dropId = extractJsonString(inbound, "drop_id");
        long epoch = extractJsonLong(inbound, "authority_epoch", epochFallback);
        long seq = extractJsonLong(inbound, "seq", 0L);

        if (inbound.contains("\"type\":\"drop_spawn\"") || inbound.contains("\"type\":\"drop_update\"")) {
            boolean isSpawn = inbound.contains("\"type\":\"drop_spawn\"");
            boolean ok = isSpawn ? recordDropSpawn(dropId, epoch, seq) : recordDropUpdate(dropId, epoch, seq);
            if (ok) {
                int mirrorId = allocateMirrorEntityId(dropId);
                String mappedItem = extractJsonString(inbound, "mapped_item_id");
                String rawItem = extractJsonString(inbound, "item_id");
                boolean degraded = inbound.contains("\"degraded\":true");
                String resolvedItem = degraded
                    ? "minecraft:barrier"
                    : (!mappedItem.isEmpty() ? mappedItem : (!rawItem.isEmpty() ? rawItem : "minecraft:barrier"));
                int count = (int) Math.max(1L, extractJsonLong(inbound, "count", 1L));
                double x = extractJsonDouble(inbound, "x", 0.0);
                double y = extractJsonDouble(inbound, "y", 64.0);
                double z = extractJsonDouble(inbound, "z", 0.0);
                scheduleNeoForgeDropProximityCheck(ch, sessionId, dropId, mirrorId, resolvedItem, count, x, y, z, epoch);
            }
        } else if (inbound.contains("\"type\":\"drop_despawn\"")) {
            recordDropDespawn(dropId, epoch, seq);
        } else if (inbound.contains("\"type\":\"drop_pickup_ack\"")) {
            boolean accepted = inbound.contains("\"accepted\":true");
            handleDropPickupAck(dropId, accepted);
        }
    }

    private static void scheduleNeoForgeMirrorRemove(int mirrorId) {
        try {
            Class<?> mcClass = CombinerBusAgent.findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = CombinerBusAgent.invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;
            Runnable removeTask = () -> {
                try {
                    Object level = CombinerBusAgent.getFieldValue(mc, "level", "field_1687");
                    if (level == null) return;
                    Class<?> reasonClass = CombinerBusAgent.findLoadedClass(
                        "net.minecraft.world.entity.Entity$RemovalReason",
                        "net.minecraft.class_1297$class_5529"
                    );
                    Object discarded = reasonClass != null
                        ? CombinerBusAgent.getStaticField(reasonClass, "DISCARDED", "field_26999")
                        : null;
                    if (discarded != null) {
                        CombinerBusAgent.invokeMethod(
                            level,
                            "removeEntity",
                            new Class<?>[]{int.class, reasonClass},
                            new Object[]{mirrorId, discarded}
                        );
                    }
                } catch (Throwable ignored) {
                }
            };
            CombinerBusAgent.invokeOneArg(mc, removeTask, "execute", "method_40000");
        } catch (Throwable ignored) {
        }
    }

    private static void scheduleNeoForgeDropProximityCheck(
        SocketChannel ch,
        String sessionId,
        String dropId,
        int mirrorId,
        String itemId,
        int count,
        double x,
        double y,
        double z,
        long epoch
    ) {
        if (ch == null || mirrorId >= 0) return;
        try {
            Class<?> mcClass = CombinerBusAgent.findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = CombinerBusAgent.invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;
            Runnable task = () -> {
                try {
                    if (!isDropActive(dropId)) return;
                    Object level = CombinerBusAgent.getFieldValue(mc, "level", "field_1687");
                    Object player = CombinerBusAgent.getFieldValue(mc, "player", "field_1724");
                    if (player == null) return;
                    if (level != null) {
                        Object stack = null;
                        Class<?> regClass = CombinerBusAgent.findLoadedClass("net.minecraft.core.registries.BuiltInRegistries", "net.minecraft.class_7923");
                        Object itemReg = regClass != null ? CombinerBusAgent.getStaticField(regClass, "ITEM", "field_41178") : null;
                        Class<?> rlClass = CombinerBusAgent.findLoadedClass("net.minecraft.resources.ResourceLocation", "net.minecraft.class_2960");
                        Class<?> stackClass = CombinerBusAgent.findLoadedClass("net.minecraft.world.item.ItemStack", "net.minecraft.class_1799");
                        if (itemReg != null && rlClass != null && stackClass != null) {
                            stack = CombinerBusAgent.buildItemStack(itemReg, rlClass, stackClass, itemId, Math.max(1, count));
                            if (stack == null) {
                                stack = CombinerBusAgent.buildItemStack(itemReg, rlClass, stackClass, "minecraft:barrier", Math.max(1, count));
                            }
                        }

                        Object existing = CombinerBusAgent.invokeMethod(
                            level,
                            "getEntity",
                            new Class<?>[]{int.class},
                            new Object[]{mirrorId}
                        );
                        if (existing != null) {
                            if (stack != null) {
                                CombinerBusAgent.invokeOneArg(existing, stack, "setItem", "method_6979");
                            }
                            CombinerBusAgent.invokeMethod(existing, "setPos", new Class<?>[]{double.class, double.class, double.class}, new Object[]{x, y, z});
                        } else {
                            Class<?> etClass = CombinerBusAgent.findLoadedClass("net.minecraft.world.entity.EntityType", "net.minecraft.class_1299");
                            Object etOpt = etClass != null ? CombinerBusAgent.invokeStaticMethod(etClass, "byString", new Class<?>[]{String.class}, new Object[]{"minecraft:item"}) : null;
                            if (etOpt instanceof java.util.Optional<?> opt && opt.isPresent()) {
                                Object created = CombinerBusAgent.createEntityFromType(opt.get(), level);
                                if (created != null) {
                                    java.util.UUID mirrorUuid = java.util.UUID.nameUUIDFromBytes(("combiner-drop:" + dropId).getBytes(java.nio.charset.StandardCharsets.UTF_8));
                                    CombinerBusAgent.invokeOneArg(created, mirrorUuid, "setUUID", "method_5842");
                                    CombinerBusAgent.invokeMethod(created, "setId", new Class<?>[]{int.class}, new Object[]{mirrorId});
                                    CombinerBusAgent.invokeMethod(created, "setNoGravity", new Class<?>[]{boolean.class}, new Object[]{true});
                                    CombinerBusAgent.invokeNoArg(created, "setNeverPickUp", "method_6975");
                                    if (stack != null) {
                                        CombinerBusAgent.invokeOneArg(created, stack, "setItem", "method_6979");
                                    }
                                    CombinerBusAgent.invokeMethod(created, "setPos", new Class<?>[]{double.class, double.class, double.class}, new Object[]{x, y, z});
                                    Class<?> entityBase = CombinerBusAgent.findLoadedClass("net.minecraft.world.entity.Entity", "net.minecraft.class_1297");
                                    if (entityBase != null) {
                                        CombinerBusAgent.invokeMethod(level, "addEntity", new Class<?>[]{entityBase}, new Object[]{created});
                                    }
                                }
                            }
                        }
                    }
                    // Do NOT auto-send drop_pickup_intent from NeoForge mirror proximity:
                    // the mirrored player stands at Fabric's exact coordinates, and Rust
                    // optimistically tombstones the drop on pickup intent, which freezes
                    // subsequent drop_update packets (leaving the mirrored item floating mid-air).
                    // Fabric is the sole pickup authority and drives drop_despawn on real pickup.
                } catch (Throwable ignored) {
                }
            };
            CombinerBusAgent.invokeOneArg(mc, task, "execute", "method_40000");
        } catch (Throwable ignored) {
        }
    }

    /**
     * Validates a combat attack intent. Always fails closed when
     * {@link #REAL_CROSS_PROCESS_ATTACK_EXEC_ENABLED} is false.
     */
    public static String validateAttackIntent(
        String attackerId,
        double distance,
        long timestampMs,
        boolean targetAlive
    ) {
        if (!REAL_CROSS_PROCESS_ATTACK_EXEC_ENABLED) {
            return "attack_authority_unavailable";
        }
        if (!targetAlive) {
            return "target_already_dead";
        }
        if (!Double.isFinite(distance) || distance > MAX_ATTACK_REACH) {
            return "out_of_reach";
        }
        if (attackerId == null || attackerId.isBlank()) {
            return "invalid_attacker";
        }
        synchronized (dropStateLock) {
            Long prev = lastAttackMsByAttacker.get(attackerId);
            if (prev != null && (timestampMs - prev) < MIN_ATTACK_COOLDOWN_MS) {
                return "cooldown_active";
            }
            putBoundedTimestamp(lastAttackMsByAttacker, attackerId, timestampMs, MIN_ATTACK_COOLDOWN_MS * 4L, MAX_ATTACK_TIMESTAMPS);
            return "ok";
        }
    }

    public static String buildDropSpawnJson(
        String sessionId,
        String dropId,
        String itemId,
        int count,
        double x,
        double y,
        double z,
        double vx,
        double vy,
        double vz,
        long epoch,
        long seq
    ) {
        return String.format(
            Locale.ROOT,
            "{\"type\":\"drop_spawn\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"seq\":%d,\"drop_id\":\"%s\",\"item_id\":\"%s\",\"count\":%d,\"x\":%.3f,\"y\":%.3f,\"z\":%.3f,\"vx\":%.3f,\"vy\":%.3f,\"vz\":%.3f}\n",
            esc(sessionId), epoch, seq, esc(dropId), esc(itemId), Math.max(0, count), x, y, z, vx, vy, vz
        );
    }

    public static String buildDropUpdateJson(
        String sessionId,
        String dropId,
        String itemId,
        int count,
        double x,
        double y,
        double z,
        double vx,
        double vy,
        double vz,
        long epoch,
        long seq
    ) {
        return String.format(
            Locale.ROOT,
            "{\"type\":\"drop_update\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"seq\":%d,\"drop_id\":\"%s\",\"item_id\":\"%s\",\"count\":%d,\"x\":%.3f,\"y\":%.3f,\"z\":%.3f,\"vx\":%.3f,\"vy\":%.3f,\"vz\":%.3f}\n",
            esc(sessionId), epoch, seq, esc(dropId), esc(itemId), Math.max(0, count), x, y, z, vx, vy, vz
        );
    }

    public static String buildDropDespawnJson(String sessionId, String dropId, long epoch, long seq) {
        return String.format(
            Locale.ROOT,
            "{\"type\":\"drop_despawn\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"seq\":%d,\"drop_id\":\"%s\"}\n",
            esc(sessionId), epoch, seq, esc(dropId)
        );
    }

    public static String buildDropPickupIntentJson(String sessionId, String dropId, long epoch) {
        return String.format(
            Locale.ROOT,
            "{\"type\":\"drop_pickup_intent\",\"to\":\"fabric\",\"loader\":\"neoforge\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"drop_id\":\"%s\"}\n",
            esc(sessionId), epoch, esc(dropId)
        );
    }

    public static String buildDropPickupAckJson(
        String sessionId,
        String dropId,
        String itemId,
        int count,
        String claimant,
        long epoch,
        boolean accepted,
        String reason
    ) {
        return String.format(
            Locale.ROOT,
            "{\"type\":\"drop_pickup_ack\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"drop_id\":\"%s\",\"item_id\":\"%s\",\"count\":%d,\"claimant\":\"%s\",\"accepted\":%s,\"reason\":\"%s\"}\n",
            esc(sessionId), epoch, esc(dropId), esc(itemId), Math.max(0, count), esc(claimant), accepted, esc(reason)
        );
    }

    private static String extractJsonString(String json, String key) {
        String marker = "\"" + key + "\":\"";
        int idx = json.indexOf(marker);
        if (idx < 0) return "";
        int start = idx + marker.length();
        int end = json.indexOf('"', start);
        if (end < 0) return "";
        return json.substring(start, end);
    }

    private static double extractJsonDouble(String json, String key, double fallback) {
        String marker = "\"" + key + "\":";
        int idx = json.indexOf(marker);
        if (idx < 0) return fallback;
        int start = idx + marker.length();
        int end = start;
        while (end < json.length() && (Character.isDigit(json.charAt(end)) || json.charAt(end) == '-' || json.charAt(end) == '.' || json.charAt(end) == 'E' || json.charAt(end) == 'e' || json.charAt(end) == '+')) {
            end++;
        }
        if (end == start) return fallback;
        try {
            return Double.parseDouble(json.substring(start, end));
        } catch (NumberFormatException ignored) {
            return fallback;
        }
    }

    private static long extractJsonLong(String json, String key, long fallback) {
        String marker = "\"" + key + "\":";
        int idx = json.indexOf(marker);
        if (idx < 0) return fallback;
        int start = idx + marker.length();
        int end = start;
        while (end < json.length() && (Character.isDigit(json.charAt(end)) || json.charAt(end) == '-')) {
            end++;
        }
        if (end == start) return fallback;
        try {
            return Long.parseLong(json.substring(start, end));
        } catch (NumberFormatException ignored) {
            return fallback;
        }
    }

    private static String esc(String s) {
        if (s == null) return "";
        return s.replace("\\", "\\\\").replace("\"", "\\\"").replace("\n", "").replace("\r", "");
    }

    public static void main(String[] args) {
        reset();
        if (recordDropSpawn("d0", 1L, 0L)) {
            throw new AssertionError("seq=0 must be rejected");
        }
        if (!recordDropSpawn("d1", 1L, 1L) || !isDropActive("d1")) {
            throw new AssertionError("d1 spawn should succeed");
        }
        if (!recordDropUpdate("d1", 1L, 2L)) {
            throw new AssertionError("d1 update with higher seq should succeed");
        }
        if (recordDropSpawn("d1", 1L, 2L)) {
            throw new AssertionError("duplicate seq must be rejected");
        }
        if (!canSendPickupIntent("d1", 1000L) || canSendPickupIntent("d1", 1100L)) {
            throw new AssertionError("pickup intent cooldown should rate-limit");
        }
        handleNeoForgeInbound(null, buildDropPickupAckJson("sess-1", "d1", "minecraft:diamond", 1, "neoforge", 1L, true, "ok"), "sess-1", 1L);
        if (isDropActive("d1") || !isDropTombstoned("d1")) {
            throw new AssertionError("accepted pickup ack must tombstone drop");
        }
        if (recordDropSpawn("d1", 1L, 3L)) {
            throw new AssertionError("tombstoned drop must not resurrect");
        }
        String attackCheck = validateAttackIntent("p1", 2.0, 1000L, true);
        if (!"attack_authority_unavailable".equals(attackCheck)) {
            throw new AssertionError("attack gate must stay closed: " + attackCheck);
        }
        String spawnJson = buildDropSpawnJson("sess-1", "d2", "minecraft:diamond", 1, 1, 64, 2, 0, 0.1, 0, 1L, 4L);
        if (!spawnJson.contains("\"session_id\":\"sess-1\"") || !spawnJson.contains("\"type\":\"drop_spawn\"")) {
            throw new AssertionError("spawn json missing session_id: " + spawnJson);
        }
        reset();
        if (isDropTombstoned("d1")) {
            throw new AssertionError("reset must clear tombstones");
        }
        // Verify FIFO tombstone eviction when exceeding MAX_REMOVED_DROP_IDS
        long s = 1L;
        for (int i = 0; i <= MAX_REMOVED_DROP_IDS; i++) {
            String id = "evict-" + i;
            recordDropDespawn(id, 1L, s++);
        }
        if (isDropTombstoned("evict-0")) {
            throw new AssertionError("oldest tombstone evict-0 must be evicted when exceeding MAX_REMOVED_DROP_IDS");
        }
        if (!isDropTombstoned("evict-" + MAX_REMOVED_DROP_IDS)) {
            throw new AssertionError("newest tombstone must remain after eviction");
        }
        reset();
        System.out.println("CombatDropSyncBridge self-test PASS");
    }
}
