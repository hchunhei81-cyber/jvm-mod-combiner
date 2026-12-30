package com.jvmcombiner.agent;

import java.io.IOException;
import java.nio.channels.SocketChannel;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.TreeMap;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

/**
 * MC 1.21.4 Container Sync Bridge (Chest / Barrel / Furnace / Hopper / Dispenser / Shulker).
 *
 * - Fabric (Authority): schedules single-flight main-thread sampling via mc.execute(...)
 *   to read AbstractContainerMenu slots & furnace progress safely, emitting
 *   container_snapshot / container_delta / container_close via CombinerBusAgent.writeLine.
 * - NeoForge (Mirror): receives read-only container snapshots/deltas/closes with
 *   seq/watermark/max_slots anti-dupe checks, missing-mod fallback to minecraft:barrier,
 *   and full-slot main-thread Executor mirroring (writing ItemStack.EMPTY to cleared slots).
 */
public final class ContainerSyncBridge {
    /** High-risk cross-process container mutation gate: strictly false (fail-closed). */
    public static final boolean REAL_CROSS_PROCESS_CONTAINER_MUTATION_ENABLED = false;
    public static final String FALLBACK_MISSING_MOD_ITEM = "minecraft:barrier";
    public static final int MAX_CONTAINER_SLOTS = 256;

    private static final AtomicLong containerSeq = new AtomicLong(0L);
    private static final AtomicLong mirrorErrorCount = new AtomicLong(0L);
    private static final AtomicBoolean fabricSampleInFlight = new AtomicBoolean(false);

    // Fabric authority state (accessed on MC main thread or reset())
    private static volatile String activeFabricContainerId = null;
    private static volatile String activeFabricContainerType = "generic";
    private static volatile int activeFabricFurnaceCookPct = -1;
    private static final Map<Integer, SlotItem> fabricSlotCache = new ConcurrentHashMap<>();

    // NeoForge mirror state
    private static volatile String mirrorOpenContainerId = null;
    private static volatile int mirrorMaxSlots = 0;
    private static volatile long mirrorLastSeq = 0L;
    private static final Map<Integer, SlotItem> mirrorSlots = new ConcurrentHashMap<>();
    private static final Map<String, Long> mirrorClosedWatermarks = new ConcurrentHashMap<>();

    private ContainerSyncBridge() {}

    /**
     * Full identity for cross-process container mirroring.
     * {@code menuId} is strictly auxiliary and never sufficient on its own.
     */
    public static final class ContainerIdentity {
        public final String sessionId;
        public final long worldEpoch;
        public final String dimensionId;
        public final String containerType;
        public final boolean hasPos;
        public final int x;
        public final int y;
        public final int z;
        public final long generation;
        public final int menuId; // auxiliary only

        public ContainerIdentity(
            String sessionId,
            long worldEpoch,
            String dimensionId,
            String containerType,
            boolean hasPos,
            int x,
            int y,
            int z,
            long generation,
            int menuId
        ) {
            this.sessionId = sessionId == null ? "" : sessionId;
            this.worldEpoch = worldEpoch;
            this.dimensionId = dimensionId == null ? "" : dimensionId;
            this.containerType = containerType == null ? "" : containerType;
            this.hasPos = hasPos;
            this.x = x;
            this.y = y;
            this.z = z;
            this.generation = generation;
            this.menuId = menuId;
        }

        public boolean matchesTarget(ContainerIdentity other) {
            if (other == null) return false;
            if (this.sessionId.isEmpty() || !this.sessionId.equals(other.sessionId)) return false;
            if (this.worldEpoch != other.worldEpoch) return false;
            if (this.dimensionId.isEmpty() || !this.dimensionId.equals(other.dimensionId)) return false;
            if (this.containerType.isEmpty() || !this.containerType.equals(other.containerType)) return false;
            if (this.hasPos != other.hasPos) return false;
            if (this.hasPos && (this.x != other.x || this.y != other.y || this.z != other.z)) return false;
            return this.generation == other.generation;
        }
    }

    /**
     * Fail-closed identity guard before applying any mirror snapshot/delta.
     * Rejects mismatched identity even when {@code incomingSeq > currentSeq}.
     */
    public static boolean validateMirrorIdentity(
        ContainerIdentity activeMirror,
        ContainerIdentity incoming,
        boolean fabricClosed,
        long incomingSeq,
        long currentSeq
    ) {
        if (fabricClosed) return false;
        if (activeMirror == null || incoming == null) return false;
        if (!activeMirror.matchesTarget(incoming)) return false;
        return incomingSeq >= currentSeq;
    }

    public static final class SlotItem {
        public final int slot;
        public final String itemId;
        public final int count;
        public final boolean degraded;

        public SlotItem(int slot, String itemId, int count, boolean degraded) {
            this.slot = slot;
            this.itemId = itemId == null ? "minecraft:air" : itemId;
            this.count = Math.max(0, Math.min(255, count));
            this.degraded = degraded;
        }

        public boolean isEmpty() {
            return count <= 0 || itemId.isEmpty() || "minecraft:air".equals(itemId);
        }

        @Override
        public boolean equals(Object o) {
            if (this == o) return true;
            if (!(o instanceof SlotItem other)) return false;
            return slot == other.slot
                && count == other.count
                && degraded == other.degraded
                && itemId.equals(other.itemId);
        }

        @Override
        public int hashCode() {
            int r = Integer.hashCode(slot);
            r = 31 * r + itemId.hashCode();
            r = 31 * r + Integer.hashCode(count);
            r = 31 * r + Boolean.hashCode(degraded);
            return r;
        }
    }

    public static synchronized void reset() {
        activeFabricContainerId = null;
        activeFabricContainerType = "generic";
        activeFabricFurnaceCookPct = -1;
        fabricSlotCache.clear();
        mirrorOpenContainerId = null;
        mirrorMaxSlots = 0;
        mirrorLastSeq = 0L;
        mirrorSlots.clear();
        mirrorClosedWatermarks.clear();
    }

    public static String inferContainerType(String menuClassName) {
        if (menuClassName == null || menuClassName.isEmpty()) return "generic";
        String lower = menuClassName.toLowerCase(Locale.ROOT);
        if (lower.contains("blastfurnace") || lower.contains("blast_furnace")) return "blast_furnace";
        if (lower.contains("smoker")) return "smoker";
        if (lower.contains("furnace")) return "furnace";
        if (lower.contains("hopper")) return "hopper";
        if (lower.contains("dispenser") || lower.contains("dropper")) return "dispenser";
        if (lower.contains("shulker")) return "shulker_box";
        if (lower.contains("barrel")) return "barrel";
        if (lower.contains("chest") || lower.contains("class_1707")) return "chest";
        return "generic";
    }

    public static int computeContainerSlotCount(String containerType, int totalMenuSlots) {
        if (totalMenuSlots <= 0) return 0;
        int candidate = totalMenuSlots > 36 ? (totalMenuSlots - 36) : totalMenuSlots;
        if ("furnace".equals(containerType) || "blast_furnace".equals(containerType) || "smoker".equals(containerType)) {
            candidate = Math.min(3, totalMenuSlots);
        } else if ("hopper".equals(containerType)) {
            candidate = Math.min(5, totalMenuSlots);
        } else if ("dispenser".equals(containerType) || "dropper".equals(containerType)) {
            candidate = Math.min(9, totalMenuSlots);
        }
        return Math.max(0, Math.min(MAX_CONTAINER_SLOTS, candidate));
    }

    public static String buildSnapshotJson(
        String sessionId,
        long epoch,
        String containerId,
        String containerType,
        int maxSlots,
        long seq,
        Map<Integer, SlotItem> slots,
        int furnaceCookPct
    ) {
        TreeMap<Integer, SlotItem> ordered = new TreeMap<>(slots);
        StringBuilder sb = new StringBuilder(256);
        sb.append("{\"type\":\"container_snapshot\",\"broadcast\":true,\"loader\":\"fabric\"")
          .append(",\"session_id\":\"").append(escapeJson(sessionId)).append("\"")
          .append(",\"authority_epoch\":").append(epoch)
          .append(",\"container_id\":\"").append(escapeJson(containerId)).append("\"")
          .append(",\"container_type\":\"").append(escapeJson(containerType)).append("\"")
          .append(",\"max_slots\":").append(maxSlots)
          .append(",\"seq\":").append(seq);
        if (furnaceCookPct >= 0) {
            sb.append(",\"furnace_cook_pct\":").append(Math.min(100, furnaceCookPct));
        }
        sb.append(",\"slots\":[");
        boolean first = true;
        for (SlotItem item : ordered.values()) {
            if (item == null || item.isEmpty()) continue;
            if (!first) sb.append(',');
            first = false;
            sb.append("{\"slot\":").append(item.slot)
              .append(",\"item_id\":\"").append(escapeJson(item.itemId)).append("\"")
              .append(",\"count\":").append(item.count)
              .append(",\"degraded\":").append(item.degraded)
              .append("}");
        }
        sb.append("]}\n");
        return sb.toString();
    }

    public static String buildDeltaJson(
        String sessionId,
        long epoch,
        String containerId,
        long seq,
        List<SlotItem> changes,
        int furnaceCookPct
    ) {
        StringBuilder sb = new StringBuilder(192);
        sb.append("{\"type\":\"container_delta\",\"broadcast\":true,\"loader\":\"fabric\"")
          .append(",\"session_id\":\"").append(escapeJson(sessionId)).append("\"")
          .append(",\"authority_epoch\":").append(epoch)
          .append(",\"container_id\":\"").append(escapeJson(containerId)).append("\"")
          .append(",\"seq\":").append(seq);
        if (furnaceCookPct >= 0) {
            sb.append(",\"furnace_cook_pct\":").append(Math.min(100, furnaceCookPct));
        }
        sb.append(",\"changes\":[");
        boolean first = true;
        for (SlotItem item : changes) {
            if (item == null) continue;
            if (!first) sb.append(',');
            first = false;
            sb.append("{\"slot\":").append(item.slot)
              .append(",\"item_id\":\"").append(escapeJson(item.isEmpty() ? "minecraft:air" : item.itemId)).append("\"")
              .append(",\"count\":").append(item.isEmpty() ? 0 : item.count)
              .append(",\"degraded\":").append(!item.isEmpty() && item.degraded)
              .append("}");
        }
        sb.append("]}\n");
        return sb.toString();
    }

    public static String buildCloseJson(
        String sessionId,
        long epoch,
        String containerId,
        long seq
    ) {
        return "{\"type\":\"container_close\",\"broadcast\":true,\"loader\":\"fabric\""
            + ",\"session_id\":\"" + escapeJson(sessionId) + "\""
            + ",\"authority_epoch\":" + epoch
            + ",\"container_id\":\"" + escapeJson(containerId) + "\""
            + ",\"seq\":" + seq
            + "}\n";
    }

    /**
     * Authority-side (Fabric) periodic sampler: dispatches single-flight onto MC main thread
     * via mc.execute(...) so AbstractContainerMenu.slots & ItemStack are never read off-thread.
     */
    public static void sampleFabricContainerSync(SocketChannel ch, String sessionId, long epoch) {
        if (ch == null || !ch.isOpen()) return;
        if (!fabricSampleInFlight.compareAndSet(false, true)) return;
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
                    sampleFabricContainerOnMainThread(mc, ch, sessionId, epoch);
                } catch (Throwable ignored) {
                } finally {
                    fabricSampleInFlight.set(false);
                }
            };
            Object dispatched = CombinerBusAgent.invokeOneArg(mc, task, "execute", "method_40000");
            if (dispatched == null) {
                // execute() returns void (null); task will clear fabricSampleInFlight when it runs.
            }
        } catch (Throwable ignored) {
            fabricSampleInFlight.set(false);
        }
    }

    private static void sampleFabricContainerOnMainThread(
        Object mc,
        SocketChannel ch,
        String sessionId,
        long epoch
    ) throws IOException {
        if (!ch.isOpen()) return;
        Object player = CombinerBusAgent.getFieldValue(mc, "player", "field_1724");
        if (player == null) {
            emitCloseIfOpen(ch, sessionId, epoch);
            return;
        }
        Object containerMenu = CombinerBusAgent.getFieldValue(player, "containerMenu", "field_7512");
        Object inventoryMenu = CombinerBusAgent.getFieldValue(player, "inventoryMenu", "field_7498");
        if (containerMenu == null || containerMenu == inventoryMenu) {
            emitCloseIfOpen(ch, sessionId, epoch);
            return;
        }

        Object slotsObj = CombinerBusAgent.getFieldValue(containerMenu, "slots", "field_7761");
        if (!(slotsObj instanceof List<?> rawSlots) || rawSlots.isEmpty()) {
            return;
        }
        Object menuIdObj = CombinerBusAgent.getFieldValue(containerMenu, "containerId", "field_7763");
        int menuId = menuIdObj instanceof Number n ? n.intValue() : System.identityHashCode(containerMenu);
        String containerType = inferContainerType(containerMenu.getClass().getName());
        int maxSlots = computeContainerSlotCount(containerType, rawSlots.size());
        if (maxSlots <= 0) return;

        String containerId = "menu:" + menuId + ":" + containerType;

        Class<?> regClass = CombinerBusAgent.findLoadedClass("net.minecraft.core.registries.BuiltInRegistries", "net.minecraft.class_7923");
        Object itemReg = regClass != null ? CombinerBusAgent.getStaticField(regClass, "ITEM", "field_41178") : null;
        if (itemReg == null) return;

        Map<Integer, SlotItem> current = new TreeMap<>();
        for (int i = 0; i < maxSlots && i < rawSlots.size(); i++) {
            Object slotObj = rawSlots.get(i);
            if (slotObj == null) continue;
            Object stack = CombinerBusAgent.invokeNoArg(slotObj, "getItem", "method_7677");
            if (stack == null) continue;
            Object countObj = CombinerBusAgent.invokeNoArg(stack, "getCount", "method_7947");
            int count = countObj instanceof Number n ? n.intValue() : 0;
            if (count <= 0) continue;
            String itemId = CombinerBusAgent.resolveStackItemId(itemReg, stack);
            if (itemId == null || itemId.isEmpty() || "minecraft:air".equals(itemId)) continue;
            current.put(i, new SlotItem(i, itemId, count, false));
        }

        int furnaceCookPct = sampleFurnaceCookPct(containerMenu, containerType);

        if (!containerId.equals(activeFabricContainerId)) {
            emitCloseIfOpen(ch, sessionId, epoch);
            activeFabricContainerId = containerId;
            activeFabricContainerType = containerType;
            activeFabricFurnaceCookPct = furnaceCookPct;
            fabricSlotCache.clear();
            fabricSlotCache.putAll(current);
            long seq = containerSeq.incrementAndGet();
            CombinerBusAgent.writeLine(
                ch,
                buildSnapshotJson(sessionId, epoch, containerId, containerType, maxSlots, seq, current, furnaceCookPct)
            );
        } else {
            List<SlotItem> changes = new ArrayList<>();
            for (int i = 0; i < maxSlots; i++) {
                SlotItem prev = fabricSlotCache.get(i);
                SlotItem now = current.get(i);
                if (prev == null && now == null) continue;
                if (prev != null && prev.equals(now)) continue;
                if (now == null) {
                    fabricSlotCache.remove(i);
                    changes.add(new SlotItem(i, "minecraft:air", 0, false));
                } else {
                    fabricSlotCache.put(i, now);
                    changes.add(now);
                }
            }
            boolean cookChanged = furnaceCookPct >= 0 && furnaceCookPct != activeFabricFurnaceCookPct;
            if (!changes.isEmpty() || cookChanged) {
                activeFabricFurnaceCookPct = furnaceCookPct;
                long seq = containerSeq.incrementAndGet();
                CombinerBusAgent.writeLine(
                    ch,
                    buildDeltaJson(sessionId, epoch, containerId, seq, changes, furnaceCookPct)
                );
            }
        }
    }

    private static int sampleFurnaceCookPct(Object containerMenu, String containerType) {
        if (!"furnace".equals(containerType) && !"blast_furnace".equals(containerType) && !"smoker".equals(containerType)) {
            return -1;
        }
        try {
            Object progObj = CombinerBusAgent.invokeNoArg(containerMenu, "getBurnProgress", "method_17363");
            if (progObj instanceof Number n) {
                float f = n.floatValue();
                if (Float.isFinite(f)) {
                    int pct = Math.round(f <= 1.0f ? f * 100.0f : f);
                    return Math.max(0, Math.min(100, pct));
                }
            }
        } catch (Throwable ignored) {
        }
        return -1;
    }

    private static void emitCloseIfOpen(SocketChannel ch, String sessionId, long epoch) throws IOException {
        String prev = activeFabricContainerId;
        if (prev != null) {
            activeFabricContainerId = null;
            activeFabricContainerType = "generic";
            activeFabricFurnaceCookPct = -1;
            fabricSlotCache.clear();
            long seq = containerSeq.incrementAndGet();
            CombinerBusAgent.writeLine(ch, buildCloseJson(sessionId, epoch, prev, seq));
        }
    }

    private static volatile ContainerIdentity mirrorOpenIdentity = null;

    private static ContainerIdentity parseIdentityFromJson(String json) {
        String sessionId = extractJsonString(json, "session_id");
        long worldEpoch = extractJsonLong(json, "world_epoch", extractJsonLong(json, "authority_epoch", 0L));
        String dimId = extractJsonString(json, "dimension_id");
        String containerType = extractJsonString(json, "container_type");
        boolean hasPos = json.contains("\"bx\":") && json.contains("\"by\":") && json.contains("\"bz\":");
        int x = hasPos ? (int) extractJsonLong(json, "bx", 0L) : 0;
        int y = hasPos ? (int) extractJsonLong(json, "by", 0L) : 0;
        int z = hasPos ? (int) extractJsonLong(json, "bz", 0L) : 0;
        long gen = extractJsonLong(json, "generation", 0L);
        int menuId = (int) extractJsonLong(json, "menu_id", -1L);
        return new ContainerIdentity(sessionId, worldEpoch, dimId, containerType, hasPos, x, y, z, gen, menuId);
    }

    /**
     * Mirror-side (NeoForge) inbound handler for container_snapshot / container_delta / container_close.
     */
    public static boolean handleNeoForgeInbound(String inbound) {
        if (inbound == null || inbound.isEmpty()) return false;
        if (inbound.contains("\"type\":\"container_snapshot\"")) {
            String cid = extractJsonString(inbound, "container_id");
            int maxSlots = (int) extractJsonLong(inbound, "max_slots", 27L);
            long seq = extractJsonLong(inbound, "seq", 0L);
            ContainerIdentity incoming = parseIdentityFromJson(inbound);
            if (mirrorOpenIdentity != null && !incoming.sessionId.isEmpty() && !mirrorOpenIdentity.matchesTarget(incoming)) {
                CombinerBusAgent.agentLog("[ContainerSyncBridge][NeoForgeMirror] Rejected container_snapshot: identity mismatch cid=" + cid + " seq=" + seq);
                return true;
            }
            List<SlotItem> slots = parseSlotArray(inbound, "slots");
            if (applyMirrorSnapshot(cid, maxSlots, seq, slots)) {
                if (!incoming.sessionId.isEmpty()) {
                    mirrorOpenIdentity = incoming;
                }
                scheduleNeoForgeMenuMirror(mirrorMaxSlots, new TreeMap<>(mirrorSlots));
            }
            return true;
        }
        if (inbound.contains("\"type\":\"container_delta\"")) {
            String cid = extractJsonString(inbound, "container_id");
            long seq = extractJsonLong(inbound, "seq", 0L);
            ContainerIdentity incoming = parseIdentityFromJson(inbound);
            if (mirrorOpenIdentity != null && !incoming.sessionId.isEmpty()
                && !validateMirrorIdentity(mirrorOpenIdentity, incoming, false, seq, mirrorLastSeq)) {
                CombinerBusAgent.agentLog("[ContainerSyncBridge][NeoForgeMirror] Rejected container_delta: identity mismatch cid=" + cid + " seq=" + seq);
                return true;
            }
            List<SlotItem> changes = parseSlotArray(inbound, "changes");
            if (applyMirrorDelta(cid, seq, changes)) {
                scheduleNeoForgeMenuMirror(mirrorMaxSlots, new TreeMap<>(mirrorSlots));
            }
            return true;
        }
        if (inbound.contains("\"type\":\"container_close\"")) {
            String cid = extractJsonString(inbound, "container_id");
            long seq = extractJsonLong(inbound, "seq", 0L);
            ContainerIdentity incoming = parseIdentityFromJson(inbound);
            if (mirrorOpenIdentity != null && !incoming.sessionId.isEmpty()
                && !mirrorOpenIdentity.matchesTarget(incoming)) {
                CombinerBusAgent.agentLog("[ContainerSyncBridge][NeoForgeMirror] Rejected container_close: identity mismatch cid=" + cid + " seq=" + seq);
                return true;
            }
            int prevMax = mirrorMaxSlots;
            if (applyMirrorClose(cid, seq)) {
                mirrorOpenIdentity = null;
                if (prevMax > 0) {
                    scheduleNeoForgeMenuMirror(prevMax, new TreeMap<>());
                }
            }
            return true;
        }
        return false;
    }

    public static synchronized boolean applyMirrorSnapshot(String cid, int maxSlots, long seq, List<SlotItem> slots) {
        if (cid == null || cid.isEmpty() || seq <= 0 || maxSlots <= 0 || maxSlots > MAX_CONTAINER_SLOTS) return false;
        Long closedSeq = mirrorClosedWatermarks.get(cid);
        if (closedSeq != null && seq <= closedSeq) return false;
        if (cid.equals(mirrorOpenContainerId) && seq <= mirrorLastSeq) return false;

        Map<Integer, SlotItem> nextSlots = new TreeMap<>();
        if (slots != null) {
            for (SlotItem item : slots) {
                if (item == null) continue;
                if (item.slot < 0 || item.slot >= maxSlots) return false;
                if (!item.isEmpty()) {
                    nextSlots.put(item.slot, item);
                }
            }
        }

        mirrorClosedWatermarks.remove(cid);
        mirrorOpenContainerId = cid;
        mirrorMaxSlots = maxSlots;
        mirrorLastSeq = seq;
        mirrorSlots.clear();
        mirrorSlots.putAll(nextSlots);
        return true;
    }

    public static synchronized boolean applyMirrorDelta(String cid, long seq, List<SlotItem> changes) {
        if (cid == null || cid.isEmpty() || seq <= 0) return false;
        if (!cid.equals(mirrorOpenContainerId) || seq <= mirrorLastSeq) return false;
        int limit = mirrorMaxSlots;
        if (changes != null) {
            for (SlotItem item : changes) {
                if (item == null || item.slot < 0 || item.slot >= limit) {
                    return false;
                }
            }
            for (SlotItem item : changes) {
                if (item.isEmpty()) {
                    mirrorSlots.remove(item.slot);
                } else {
                    mirrorSlots.put(item.slot, item);
                }
            }
        }
        mirrorLastSeq = seq;
        return true;
    }

    public static synchronized boolean applyMirrorClose(String cid, long seq) {
        if (cid == null || cid.isEmpty() || seq <= 0) return false;
        Long closedSeq = mirrorClosedWatermarks.get(cid);
        if (closedSeq != null && seq <= closedSeq) return false;
        if (cid.equals(mirrorOpenContainerId) && seq <= mirrorLastSeq) return false;

        if (cid.equals(mirrorOpenContainerId)) {
            mirrorOpenContainerId = null;
            mirrorMaxSlots = 0;
            mirrorSlots.clear();
            mirrorLastSeq = seq;
        }
        mirrorClosedWatermarks.put(cid, seq);
        return true;
    }

    /**
     * Full-slot main-thread mirror: iterates 0 ..< limit so cleared slots are explicitly
     * overwritten with ItemStack.EMPTY (minecraft:air x0), preventing ghost/dupe visuals.
     */
    private static void scheduleNeoForgeMenuMirror(int slotLimit, Map<Integer, SlotItem> snapshotCopy) {
        if (slotLimit <= 0) return;
        try {
            Class<?> mcClass = CombinerBusAgent.findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = CombinerBusAgent.invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;
            Runnable task = () -> {
                try {
                    Object player = CombinerBusAgent.getFieldValue(mc, "player", "field_1724");
                    if (player == null) return;
                    Object containerMenu = CombinerBusAgent.getFieldValue(player, "containerMenu", "field_7512");
                    Object inventoryMenu = CombinerBusAgent.getFieldValue(player, "inventoryMenu", "field_7498");
                    if (containerMenu == null || containerMenu == inventoryMenu) return;
                    Object slotsObj = CombinerBusAgent.getFieldValue(containerMenu, "slots", "field_7761");
                    if (!(slotsObj instanceof List<?> rawSlots) || rawSlots.isEmpty()) return;

                    Class<?> regClass = CombinerBusAgent.findLoadedClass("net.minecraft.core.registries.BuiltInRegistries", "net.minecraft.class_7923");
                    Class<?> rlClass = CombinerBusAgent.findLoadedClass("net.minecraft.resources.ResourceLocation", "net.minecraft.class_2960");
                    Class<?> stackClass = CombinerBusAgent.findLoadedClass("net.minecraft.world.item.ItemStack", "net.minecraft.class_1799");
                    if (regClass == null || rlClass == null || stackClass == null) return;
                    Object itemReg = CombinerBusAgent.getStaticField(regClass, "ITEM", "field_41178");
                    if (itemReg == null) return;

                    Object emptyStack = CombinerBusAgent.buildItemStack(itemReg, rlClass, stackClass, "minecraft:air", 0);
                    int limit = Math.min(slotLimit, rawSlots.size());
                    for (int idx = 0; idx < limit; idx++) {
                        Object slotObj = rawSlots.get(idx);
                        if (slotObj == null) continue;
                        SlotItem si = snapshotCopy.get(idx);
                        Object stack;
                        if (si == null || si.isEmpty()) {
                            stack = emptyStack;
                        } else {
                            String resolvedId = si.degraded ? FALLBACK_MISSING_MOD_ITEM : si.itemId;
                            stack = CombinerBusAgent.buildItemStack(itemReg, rlClass, stackClass, resolvedId, si.count);
                            if (stack == null && !FALLBACK_MISSING_MOD_ITEM.equals(resolvedId)) {
                                stack = CombinerBusAgent.buildItemStack(itemReg, rlClass, stackClass, FALLBACK_MISSING_MOD_ITEM, si.count);
                            }
                        }
                        if (stack != null) {
                            CombinerBusAgent.invokeOneArg(slotObj, stack, "set", "setByPlayer", "method_7673");
                        }
                    }
                } catch (Throwable t) {
                    if (mirrorErrorCount.incrementAndGet() <= 10) {
                        CombinerBusAgent.agentLog("[ContainerSyncBridge][NeoForgeMirror] menu mirror error: " + t);
                    }
                }
            };
            CombinerBusAgent.invokeOneArg(mc, task, "execute", "method_40000");
        } catch (Throwable ignored) {
        }
    }

    public static List<SlotItem> parseSlotArray(String json, String fieldName) {
        List<SlotItem> out = new ArrayList<>();
        String needle = "\"" + fieldName + "\":[";
        int start = json.indexOf(needle);
        if (start < 0) return out;
        int i = start + needle.length();
        int end = json.indexOf(']', i);
        if (end < 0) return out;
        String body = json.substring(i, end);
        int pos = 0;
        while (pos < body.length()) {
            int objStart = body.indexOf('{', pos);
            if (objStart < 0) break;
            int objEnd = body.indexOf('}', objStart);
            if (objEnd < 0) break;
            String obj = body.substring(objStart, objEnd + 1);
            int slot = (int) extractJsonLong(obj, "slot", -1L);
            String itemId = extractJsonString(obj, "item_id");
            int count = (int) extractJsonLong(obj, "count", 0L);
            boolean degraded = obj.contains("\"degraded\":true");
            if (slot >= 0) {
                out.add(new SlotItem(slot, itemId, count, degraded));
            }
            pos = objEnd + 1;
        }
        return out;
    }

    private static String escapeJson(String s) {
        if (s == null) return "";
        return s.replace("\\", "\\\\")
            .replace("\"", "\\\"")
            .replace("\n", "\\n")
            .replace("\r", "\\r")
            .replace("\t", "\\t");
    }

    private static String extractJsonString(String json, String key) {
        String needle = "\"" + key + "\":\"";
        int i = json.indexOf(needle);
        if (i < 0) return "";
        int start = i + needle.length();
        int end = json.indexOf('"', start);
        return end > start ? json.substring(start, end) : "";
    }

    private static long extractJsonLong(String json, String key, long def) {
        String needle = "\"" + key + "\":";
        int i = json.indexOf(needle);
        if (i < 0) return def;
        int start = i + needle.length();
        int end = start;
        while (end < json.length() && (Character.isDigit(json.charAt(end)) || json.charAt(end) == '-')) {
            end++;
        }
        if (end == start) return def;
        try {
            return Long.parseLong(json.substring(start, end));
        } catch (NumberFormatException e) {
            return def;
        }
    }

    /** Self-test entrypoint for Java serialization & anti-dupe boundary verification. */
    public static void main(String[] args) {
        reset();
        if (REAL_CROSS_PROCESS_CONTAINER_MUTATION_ENABLED) {
            throw new AssertionError("High-risk container mutation gate must be false");
        }
        if (!"furnace".equals(inferContainerType("net.minecraft.world.inventory.FurnaceMenu"))) {
            throw new AssertionError("inferContainerType failed for FurnaceMenu");
        }
        if (computeContainerSlotCount("chest", 63) != 27) {
            throw new AssertionError("computeContainerSlotCount failed for 63-slot chest");
        }

        Map<Integer, SlotItem> snap = new TreeMap<>();
        snap.put(0, new SlotItem(0, "minecraft:diamond", 16, false));
        snap.put(1, new SlotItem(1, FALLBACK_MISSING_MOD_ITEM, 1, true));
        String snapJson = buildSnapshotJson("sess-1", 2L, "menu:1:furnace", "furnace", 3, 10L, snap, 45);
        if (!snapJson.contains("\"furnace_cook_pct\":45")) {
            throw new AssertionError("furnace_cook_pct missing from snapshot json");
        }
        List<SlotItem> parsed = parseSlotArray(snapJson, "slots");
        if (parsed.size() != 2 || !applyMirrorSnapshot("menu:1:furnace", 3, 10L, parsed)) {
            throw new AssertionError("applyMirrorSnapshot failed");
        }
        // Replay rejected
        if (applyMirrorSnapshot("menu:1:furnace", 3, 10L, parsed)) {
            throw new AssertionError("Replay snapshot should be rejected");
        }
        // Out-of-range delta slot (>= max_slots=3) must be rejected atomically
        List<SlotItem> badDelta = List.of(
            new SlotItem(0, "minecraft:air", 0, false),
            new SlotItem(3, "minecraft:coal", 1, false)
        );
        if (applyMirrorDelta("menu:1:furnace", 11L, badDelta)) {
            throw new AssertionError("Out-of-range delta slot should be rejected");
        }
        if (!mirrorSlots.containsKey(0)) {
            throw new AssertionError("Atomic delta rollback failed: slot 0 was mutated");
        }
        // Valid delta clearing slot 0
        List<SlotItem> delta = List.of(new SlotItem(0, "minecraft:air", 0, false));
        String deltaJson = buildDeltaJson("sess-1", 2L, "menu:1:furnace", 11L, delta, 60);
        if (!applyMirrorDelta("menu:1:furnace", 11L, parseSlotArray(deltaJson, "changes"))) {
            throw new AssertionError("applyMirrorDelta failed");
        }
        if (mirrorSlots.containsKey(0) || mirrorMaxSlots != 3) {
            throw new AssertionError("Slot 0 should be cleared and mirrorMaxSlots should remain 3");
        }
        // Close & anti-dupe late delta + out-of-order close
        if (!applyMirrorClose("menu:1:furnace", 12L)) {
            throw new AssertionError("applyMirrorClose failed");
        }
        if (applyMirrorDelta("menu:1:furnace", 13L, delta)) {
            throw new AssertionError("Late delta after close should be rejected");
        }
        if (!applyMirrorSnapshot("menu:1:furnace", 3, 14L, parsed)) {
            throw new AssertionError("Reopen with seq=14 should succeed");
        }
        if (applyMirrorClose("menu:1:furnace", 12L)) {
            throw new AssertionError("Out-of-order close(seq=12) must not close seq=14 container");
        }
        reset();
        if (mirrorOpenContainerId != null || mirrorMaxSlots != 0 || !mirrorSlots.isEmpty()) {
            throw new AssertionError("reset() did not clear mirror state");
        }
        System.out.println("ContainerSyncBridge self-test: ALL PASSED");
    }
}
