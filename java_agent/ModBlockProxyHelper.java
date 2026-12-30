package com.jvmcombiner.agent;

import java.nio.channels.SocketChannel;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Bidirectional Mod Block Collision Proxy & Window-Focus Handover Helper.
 *
 * <p>Enables Create (and other NeoForge-only mod blocks) to be built freely when
 * the NeoForge window is focused while maintaining solid collision placeholders
 * in Fabric without echo/overwrite loops:
 * <ul>
 *   <li>NeoForge scans nearby non-vanilla blocks ({@code namespace != "minecraft"})
 *       and emits {@code mod_block_proxy} ({@code place} / {@code remove}) to Fabric.</li>
 *   <li>Fabric places/clears the DataBus-selected solid collision placeholder block
 *       on both ClientLevel and integrated ServerLevel, pre-updating {@code fabricBlockCache}
 *       so Fabric never echoes {@code block_sync} back over NeoForge's real Create block.</li>
 *   <li>If the player breaks a placeholder block in Fabric, Fabric marks
 *       {@code "proxy_broken":true} on {@code block_sync} so NeoForge breaks the
 *       corresponding Create block cleanly.</li>
 * </ul>
 */
public final class ModBlockProxyHelper {
    private static final AtomicBoolean NEOFORGE_SAMPLING = new AtomicBoolean(false);
    private static final AtomicLong PROXY_SEQ = new AtomicLong(0L);

    /** Coordinates in NeoForge currently occupied by a non-vanilla mod block ("x,y,z" -> blockId). */
    private static final Map<String, String> neoforgeActiveModBlocks = new ConcurrentHashMap<>();
    /** Fast singleton BlockState reference cache on NeoForge ("x,y,z" -> BlockState). */
    private static final Map<String, Object> neoforgeStateCache = new ConcurrentHashMap<>();

    /** Coordinates in Fabric currently holding a proxy collision block for a NeoForge mod block ("x,y,z" -> proxyBlockId). */
    private static final Map<String, String> fabricProxiedCoords = new ConcurrentHashMap<>();

    private ModBlockProxyHelper() {}

    public static void reset() {
        NEOFORGE_SAMPLING.set(false);
        neoforgeActiveModBlocks.clear();
        neoforgeStateCache.clear();
        fabricProxiedCoords.clear();
    }

    public static boolean isNonVanillaId(String id) {
        if (id == null || id.isEmpty()) return false;
        int colon = id.indexOf(':');
        if (colon <= 0) return false;
        return !id.startsWith("minecraft:");
    }

    /**
     * Returns true when NeoForge is actively controlled by the user (window focused
     * or an in-game GUI screen such as Creative Inventory / Pondering is open)
     * AFTER at least one initial world-entry pose sync has completed.
     */
    public static boolean isNeoForgeUserControlling(Object mc, boolean initialPoseSynced) {
        if (mc == null || !initialPoseSynced) return false;
        try {
            Object screen = CombinerBusAgent.getFieldValue(mc, "screen", "field_1755");
            if (screen != null) return true;
            Object active = CombinerBusAgent.invokeNoArg(mc, "isWindowActive", "method_1569");
            return Boolean.TRUE.equals(active);
        } catch (Throwable ignored) {
            return false;
        }
    }

    /**
     * Protects live NeoForge mod blocks (e.g. {@code create:water_wheel}) from being
     * overwritten by Fabric's air/placeholder {@code block_sync}, unless Fabric explicitly
     * broke the proxy collision block ({@code proxyBrokenByFabric == true}).
     */
    public static boolean shouldProtectNeoForgeModBlock(
        int bx,
        int by,
        int bz,
        String incomingBlockId,
        boolean proxyBrokenByFabric
    ) {
        String key = bx + "," + by + "," + bz;
        if (!neoforgeActiveModBlocks.containsKey(key)) {
            return false;
        }
        boolean isAir = "minecraft:air".equals(incomingBlockId) || "minecraft:cave_air".equals(incomingBlockId);
        if (proxyBrokenByFabric && isAir) {
            neoforgeActiveModBlocks.remove(key);
            neoforgeStateCache.remove(key);
            return false;
        }
        return true;
    }

    /**
     * Consumes Fabric-side proxy tracking when Fabric's player breaks a proxied placeholder block.
     * Returns true if {@code ckey} was a proxied mod block that just became air.
     */
    public static boolean consumeFabricProxyBroken(String ckey, String newBlockId) {
        if (ckey == null) return false;
        boolean isAir = "minecraft:air".equals(newBlockId) || "minecraft:cave_air".equals(newBlockId);
        if (!isAir) {
            return false;
        }
        return fabricProxiedCoords.remove(ckey) != null;
    }

    /**
     * Samples a 9x6x9 reach around NeoForge's player on the MC main thread using an O(1)
     * BlockState reference cache and sends {@code mod_block_proxy} diffs to Fabric.
     */
    public static void sampleNeoForgeModBlocks(SocketChannel ch, String sessionId, long epoch) {
        if (ch == null) return;
        if (!NEOFORGE_SAMPLING.compareAndSet(false, true)) {
            return;
        }
        try {
            Class<?> mcClass = CombinerBusAgent.findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) {
                NEOFORGE_SAMPLING.set(false);
                return;
            }
            Object mc = CombinerBusAgent.invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) {
                NEOFORGE_SAMPLING.set(false);
                return;
            }
            Runnable task = () -> {
                try {
                    Object player = CombinerBusAgent.getFieldValue(mc, "player", "field_1724");
                    Object level = CombinerBusAgent.getFieldValue(mc, "level", "field_1724".equals("level") ? "field_1687" : "field_1687");
                    if (player == null || level == null) return;
                    Class<?> regClass = CombinerBusAgent.getCachedRegClass();
                    Object blockReg = CombinerBusAgent.getCachedBlockReg(regClass);
                    if (blockReg == null) return;

                    Object blockPos = CombinerBusAgent.invokeNoArg(player, "blockPosition", "method_24515");
                    if (blockPos == null) return;
                    java.lang.reflect.Constructor<?> bpCtor = CombinerBusAgent.getCachedBlockPosCtor(blockPos);
                    if (bpCtor == null) return;

                    if (neoforgeStateCache.size() > 4096) {
                        neoforgeStateCache.clear();
                    }

                    int px = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(blockPos, "getX", "method_10263"));
                    int py = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(blockPos, "getY", "method_10264"));
                    int pz = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(blockPos, "getZ", "method_10260"));

                    StringBuilder batch = new StringBuilder();
                    int emitted = 0;
                    for (int dx = -4; dx <= 4 && emitted < 24; dx++) {
                        for (int dy = -2; dy <= 3 && emitted < 24; dy++) {
                            for (int dz = -4; dz <= 4 && emitted < 24; dz++) {
                                int cx = px + dx, cy = py + dy, cz = pz + dz;
                                String ckey = cx + "," + cy + "," + cz;
                                Object cpos = bpCtor.newInstance(cx, cy, cz);
                                Object cstate = CombinerBusAgent.getBlockStateFast(level, cpos);
                                if (cstate == null) continue;
                                Object prevState = neoforgeStateCache.get(ckey);
                                if (prevState == cstate) {
                                    continue;
                                }
                                neoforgeStateCache.put(ckey, cstate);
                                Object cblock = CombinerBusAgent.getBlockFast(cstate);
                                String cid = CombinerBusAgent.resolveRegistryKeyFast(blockReg, cblock, "minecraft:air");
                                if ("minecraft:void_air".equals(cid)) continue;

                                if (isNonVanillaId(cid)) {
                                    String prevMod = neoforgeActiveModBlocks.put(ckey, cid);
                                    if (!cid.equals(prevMod)) {
                                        emitted++;
                                        long seq = PROXY_SEQ.incrementAndGet();
                                        appendProxyJson(batch, sessionId, epoch, cx, cy, cz, cid, "place", seq);
                                    }
                                } else {
                                    String removedMod = neoforgeActiveModBlocks.remove(ckey);
                                    if (removedMod != null) {
                                        boolean isAir = "minecraft:air".equals(cid) || "minecraft:cave_air".equals(cid);
                                        if (isAir) {
                                            emitted++;
                                            long seq = PROXY_SEQ.incrementAndGet();
                                            appendProxyJson(batch, sessionId, epoch, cx, cy, cz, removedMod, "remove", seq);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if (batch.length() > 0) {
                        CombinerBusAgent.writeLine(ch, batch.toString());
                    }
                } catch (Throwable ignored) {
                } finally {
                    NEOFORGE_SAMPLING.set(false);
                }
            };
            Object dispatched = CombinerBusAgent.invokeOneArg(mc, task, "execute", "method_40000");
            if (dispatched == null) {
                NEOFORGE_SAMPLING.set(false);
            }
        } catch (Throwable ignored) {
            NEOFORGE_SAMPLING.set(false);
        }
    }

    static void appendProxyJson(
        StringBuilder out,
        String sessionId,
        long epoch,
        int bx,
        int by,
        int bz,
        String modBlockId,
        String action,
        long seq
    ) {
        out.append("{\"type\":\"mod_block_proxy\",\"to\":\"fabric\",\"loader\":\"neoforge\",\"session_id\":\"")
            .append(CombinerBusAgent.escapeJson(sessionId))
            .append("\",\"authority_epoch\":").append(epoch)
            .append(",\"bx\":").append(bx)
            .append(",\"by\":").append(by)
            .append(",\"bz\":").append(bz)
            .append(",\"mod_block_id\":\"").append(CombinerBusAgent.escapeJson(modBlockId))
            .append("\",\"proxy_action\":\"").append(CombinerBusAgent.escapeJson(action))
            .append("\",\"seq\":").append(seq)
            .append("}\n");
    }

    /**
     * Applies an inbound {@code mod_block_proxy} message on Fabric's ClientLevel and
     * integrated ServerLevel while pre-seeding {@code fabricBlockCache} to prevent echo loops.
     */
    public static void handleFabricInbound(
        String inbound,
        Map<String, String> fabricBlockCache,
        Map<String, Object> fabricBlockStateCache
    ) {
        if (inbound == null || !inbound.contains("\"type\":\"mod_block_proxy\"")) return;
        String action = extractString(inbound, "proxy_action");
        String modBlockId = extractString(inbound, "mod_block_id");
        String proxyBlockId = extractString(inbound, "proxy_block_id");
        int bx = (int) extractLong(inbound, "bx", 0L);
        int by = (int) extractLong(inbound, "by", 0L);
        int bz = (int) extractLong(inbound, "bz", 0L);

        final String targetBlockId;
        String key = bx + "," + by + "," + bz;
        if ("remove".equals(action)) {
            targetBlockId = "minecraft:air";
            fabricProxiedCoords.remove(key);
        } else if ("place".equals(action)) {
            targetBlockId = (proxyBlockId == null || proxyBlockId.isEmpty())
                ? "minecraft:polished_andesite"
                : proxyBlockId;
            fabricProxiedCoords.put(key, targetBlockId);
        } else {
            return;
        }

        if (fabricBlockCache != null) {
            fabricBlockCache.put(key, targetBlockId);
        }
        if (fabricBlockStateCache != null) {
            fabricBlockStateCache.remove(key);
        }

        CombinerBusAgent.agentLog(
            "[CombinerBusAgent][FabricProxy] Applied mod_block_proxy action=" + action
            + " mod=" + modBlockId + " -> " + targetBlockId
            + " at (" + bx + "," + by + "," + bz + ")"
        );

        try {
            Class<?> mcClass = CombinerBusAgent.findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = CombinerBusAgent.invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;

            Runnable task = () -> {
                try {
                    Object level = CombinerBusAgent.getFieldValue(mc, "level", "field_1687");
                    Object player = CombinerBusAgent.getFieldValue(mc, "player", "field_1724");
                    if (level == null || player == null) return;
                    Class<?> regClass = CombinerBusAgent.getCachedRegClass();
                    Object blockReg = CombinerBusAgent.getCachedBlockReg(regClass);
                    if (blockReg == null) return;

                    java.lang.reflect.Method tryParse = CombinerBusAgent.getCachedRlTryParse();
                    if (tryParse == null) return;
                    Object rl = tryParse.invoke(null, targetBlockId);
                    if (rl == null) return;

                    Object block = CombinerBusAgent.invokeOneArg(blockReg, rl, "getValue", "get", "method_10223");
                    if (block instanceof java.util.Optional<?> opt) {
                        block = opt.orElse(null);
                    }
                    if (block != null && block.getClass().getName().contains("Holder")) {
                        block = CombinerBusAgent.invokeNoArg(block, "value", "comp_349");
                    }
                    if (block == null) return;

                    Object blockState = CombinerBusAgent.invokeNoArg(block, "defaultBlockState", "method_9564");
                    if (blockState == null) return;

                    Object samplePos = CombinerBusAgent.invokeNoArg(player, "blockPosition", "method_24515");
                    java.lang.reflect.Constructor<?> bpCtor = CombinerBusAgent.getCachedBlockPosCtor(samplePos);
                    if (bpCtor == null) return;
                    Object targetPos = bpCtor.newInstance(bx, by, bz);

                    String serializedProps = CombinerBusAgent.serializeBlockStateProps(blockState);
                    String full = serializedProps.isEmpty() ? targetBlockId : (targetBlockId + "[" + serializedProps + "]");
                    if (fabricBlockCache != null) {
                        fabricBlockCache.put(key, full);
                    }
                    if (fabricBlockStateCache != null) {
                        fabricBlockStateCache.put(key, blockState);
                    }

                    final Integer flags = Integer.valueOf(18);
                    CombinerBusAgent.setBlockFast(level, targetPos, blockState, flags, false);

                    Object server = CombinerBusAgent.invokeNoArg(mc, "getSingleplayerServer", "method_1576");
                    if (server != null) {
                        final Object finalState = blockState;
                        Runnable serverTask = () -> {
                            try {
                                Object playerList = CombinerBusAgent.invokeNoArg(server, "getPlayerList", "method_3760");
                                Object playersObj = playerList != null
                                    ? CombinerBusAgent.invokeNoArg(playerList, "getPlayers", "method_14571")
                                    : null;
                                if (playersObj instanceof java.util.List<?> list && !list.isEmpty()) {
                                    Object sp = list.get(0);
                                    Object sl = sp != null
                                        ? CombinerBusAgent.invokeNoArg(sp, "serverLevel", "method_51469")
                                        : null;
                                    if (sl != null) {
                                        CombinerBusAgent.setBlockFast(sl, targetPos, finalState, flags, true);
                                    }
                                }
                            } catch (Throwable ignored) {
                            }
                        };
                        CombinerBusAgent.invokeOneArg(server, serverTask, "execute", "method_18854");
                    }
                } catch (Throwable ignored) {
                }
            };
            CombinerBusAgent.invokeOneArg(mc, task, "execute", "method_40000");
        } catch (Throwable ignored) {
        }
    }

    private static String extractString(String json, String key) {
        String pat = "\"" + key + "\":\"";
        int idx = json.indexOf(pat);
        if (idx < 0) return "";
        int start = idx + pat.length();
        int end = start;
        while (end < json.length()) {
            char c = json.charAt(end);
            if (c == '"' && json.charAt(end - 1) != '\\') break;
            end++;
        }
        return json.substring(start, end);
    }

    private static long extractLong(String json, String key, long fallback) {
        String pat = "\"" + key + "\":";
        int idx = json.indexOf(pat);
        if (idx < 0) return fallback;
        int start = idx + pat.length();
        int end = start;
        while (end < json.length() && (Character.isDigit(json.charAt(end)) || json.charAt(end) == '-')) {
            end++;
        }
        if (end == start) return fallback;
        try {
            return Long.parseLong(json.substring(start, end));
        } catch (NumberFormatException e) {
            return fallback;
        }
    }

    public static void main(String[] args) {
        reset();
        if (!isNonVanillaId("create:water_wheel")) throw new AssertionError("create:water_wheel must be non-vanilla");
        if (isNonVanillaId("minecraft:stone")) throw new AssertionError("minecraft:stone is vanilla");
        if (isNonVanillaId("")) throw new AssertionError("empty is not non-vanilla");

        neoforgeActiveModBlocks.put("10,64,10", "create:gearbox");
        if (!shouldProtectNeoForgeModBlock(10, 64, 10, "minecraft:air", false)) {
            throw new AssertionError("must protect NeoForge mod block from normal air sync");
        }
        if (shouldProtectNeoForgeModBlock(10, 64, 10, "minecraft:air", true)) {
            throw new AssertionError("must allow breaking when Fabric broke proxy block");
        }
        if (neoforgeActiveModBlocks.containsKey("10,64,10")) {
            throw new AssertionError("broken mod block must be removed from protection map");
        }

        Map<String, String> cache = new ConcurrentHashMap<>();
        handleFabricInbound(
            "{\"type\":\"mod_block_proxy\",\"bx\":4,\"by\":65,\"bz\":-2,\"mod_block_id\":\"create:water_wheel\",\"proxy_block_id\":\"minecraft:stripped_spruce_wood\",\"proxy_action\":\"place\"}",
            cache,
            null
        );
        if (!"minecraft:stripped_spruce_wood".equals(cache.get("4,65,-2"))) {
            throw new AssertionError("fabricBlockCache must be pre-seeded with proxy block");
        }
        if (!consumeFabricProxyBroken("4,65,-2", "minecraft:air")) {
            throw new AssertionError("consumeFabricProxyBroken must detect proxy broken to air");
        }
        if (consumeFabricProxyBroken("4,65,-2", "minecraft:air")) {
            throw new AssertionError("consumeFabricProxyBroken must be single-shot");
        }
        reset();
        System.out.println("ModBlockProxyHelper self-test PASS");
    }
}
