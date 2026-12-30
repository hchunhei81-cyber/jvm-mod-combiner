package com.jvmcombiner.agent;

import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.channels.SocketChannel;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Overlay Unified Craft Bridge for Fabric <-> NeoForge interoperability.
 *
 * <p>NeoForge side:
 * <ul>
 *   <li>Exports non-vanilla items from {@code BuiltInRegistries.ITEM} and basic
 *       shaped/shapeless recipes from {@code RecipeManager} as compact JSON lines
 *       ({@code craft_registry_sync}).</li>
 *   <li>Handles {@code craft_grant} commands on the MC main thread when
 *       {@code CRAFT_BRIDGE_ENABLED} is true (default {@code false} / fail-closed),
 *       replying with {@code craft_grant_ack}.</li>
 * </ul>
 *
 * <p>Fabric side:
 * <ul>
 *   <li>Detects inventory/creative screen open/close ({@code screen != null}) and
 *       emits {@code screen_open} on state change.</li>
 *   <li>Handles {@code craft_reserve} / {@code craft_commit} / {@code craft_rollback}
 *       for vanilla ingredients (gated by {@code CRAFT_BRIDGE_ENABLED=false} by default),
 *       replying with {@code craft_reserve_ack}.</li>
 * </ul>
 */
public final class CraftRegistryBridge {
    private static final int MAX_EXPORTED_ITEMS = 64;
    private static final int MAX_EXPORTED_RECIPES = 32;
    private static final int MAX_PENDING_RESERVATIONS = 128;

    private static final boolean DEFAULT_ENABLED = parseEnvFlag("CRAFT_BRIDGE_ENABLED", "combiner.craft_bridge.enabled");

    private static final AtomicBoolean registryExported = new AtomicBoolean(false);
    private static final AtomicBoolean registryExportInFlight = new AtomicBoolean(false);
    private static final AtomicBoolean lastScreenOpen = new AtomicBoolean(false);
    private static final AtomicBoolean screenStateInitialized = new AtomicBoolean(false);

    // Tracked pending Fabric reservations: txId -> Reservation
    private static final Object reservationLock = new Object();
    private static final Map<String, Reservation> pendingReservations = new LinkedHashMap<>();

    // Cached JPMS-safe reflection handles
    private static volatile ClassLoader cachedLoader = null;
    private static volatile Class<?> cachedMcClass = null;
    private static volatile Method cachedMcGetInstance = null;
    private static volatile Field cachedMcPlayer = null;
    private static volatile Field cachedMcLevel = null;
    private static volatile Field cachedMcScreen = null;
    private static volatile Method cachedMcExecute = null;
    private static volatile Field cachedItemRegistry = null;
    private static volatile Method cachedRegistryGetKey = null;
    private static volatile Method cachedRegistryGetOptional = null;
    private static volatile Method cachedTryParseRl = null;
    private static volatile Constructor<?> cachedItemStackCtor = null;

    enum ReservationState {
        RESERVED,
        COMMITTED,
        ROLLED_BACK
    }

    static final class Reservation {
        final String txId;
        final String ingredientId;
        final int count;
        ReservationState state;

        Reservation(String txId, String ingredientId, int count, ReservationState state) {
            this.txId = txId;
            this.ingredientId = ingredientId;
            this.count = count;
            this.state = state;
        }
    }

    public static final class ExportedItem {
        public final String id;
        public final String namespace;
        public final String displayName;

        public ExportedItem(String id, String namespace, String displayName) {
            this.id = id;
            this.namespace = namespace;
            this.displayName = displayName;
        }
    }

    public static final class ExportedRecipe {
        public final String id;
        public final String resultId;
        public final int resultCount;
        public final String kind;
        public final List<String> ingredients;

        public ExportedRecipe(String id, String resultId, int resultCount, String kind, List<String> ingredients) {
            this.id = id;
            this.resultId = resultId;
            this.resultCount = resultCount;
            this.kind = kind;
            this.ingredients = ingredients == null ? Collections.emptyList() : ingredients;
        }
    }

    private CraftRegistryBridge() {}

    private static boolean parseEnvFlag(String envName, String propName) {
        String prop = System.getProperty(propName);
        if (prop != null && !prop.isBlank()) {
            return "true".equalsIgnoreCase(prop.trim()) || "1".equals(prop.trim());
        }
        String env = System.getenv(envName);
        if (env != null && !env.isBlank()) {
            return "true".equalsIgnoreCase(env.trim()) || "1".equals(env.trim());
        }
        return false;
    }

    public static boolean isCraftBridgeEnabled() {
        return DEFAULT_ENABLED;
    }

    public static void reset() {
        registryExported.set(false);
        registryExportInFlight.set(false);
        lastScreenOpen.set(false);
        screenStateInitialized.set(false);
        synchronized (reservationLock) {
            pendingReservations.clear();
        }
    }

    /**
     * NeoForge tick hook: exports non-vanilla items and basic shaped/shapeless recipes once per session.
     */
    public static void sampleNeoForgeRegistrySync(SocketChannel ch, String sessionId, long epoch) {
        if (ch == null || registryExported.get()) {
            return;
        }
        if (!registryExportInFlight.compareAndSet(false, true)) {
            return;
        }
        try {
            Object mc = getMinecraftInstance();
            if (mc == null) {
                registryExportInFlight.set(false);
                return;
            }
            Method exec = resolveMcExecute(mc);
            Runnable task = () -> {
                try {
                    List<ExportedItem> items = collectNonVanillaItems();
                    List<ExportedRecipe> recipes = collectBasicRecipes(mc);
                    String json = buildCraftRegistrySyncJson(sessionId, epoch, items, recipes);
                    CombinerBusAgent.writeLine(ch, json);
                    registryExported.set(true);
                    CombinerBusAgent.agentLog(
                        "[CraftRegistryBridge][NeoForge] Sent craft_registry_sync items="
                            + items.size() + " recipes=" + recipes.size()
                    );
                } catch (Throwable t) {
                    CombinerBusAgent.agentLog("[CraftRegistryBridge][NeoForge] registry export error: " + t);
                } finally {
                    registryExportInFlight.set(false);
                }
            };
            if (exec != null) {
                exec.invoke(mc, task);
            } else {
                registryExportInFlight.set(false);
            }
        } catch (Throwable t) {
            registryExportInFlight.set(false);
            CombinerBusAgent.agentLog("[CraftRegistryBridge][NeoForge] schedule export error: " + t);
        }
    }

    /**
     * Fabric tick hook: emits {@code screen_open} only when screen open/close state changes.
     */
    public static void sampleFabricScreenState(SocketChannel ch, String sessionId, long epoch) {
        if (ch == null) {
            return;
        }
        try {
            Object mc = getMinecraftInstance();
            if (mc == null) {
                return;
            }
            Field screenField = resolveMcScreen(mc);
            if (screenField == null) {
                return;
            }
            Object screen = screenField.get(mc);
            boolean open = screen != null;
            String screenName = open ? screen.getClass().getSimpleName() : "";
            boolean changed = !screenStateInitialized.getAndSet(true)
                || lastScreenOpen.getAndSet(open) != open;
            if (changed) {
                String msg = buildScreenOpenJson(sessionId, epoch, open, screenName);
                CombinerBusAgent.writeLine(ch, msg);
            }
        } catch (Throwable ignored) {
            // Keep tick loop resilient if mappings differ.
        }
    }

    /**
     * NeoForge inbound dispatcher for {@code craft_grant}.
     */
    public static void handleNeoForgeInbound(SocketChannel ch, String inbound, String sessionId, long epoch) {
        if (ch == null || inbound == null || !inbound.contains("\"type\":\"craft_grant\"")) {
            return;
        }
        String txId = extractJsonString(inbound, "tx_id");
        String itemId = extractJsonString(inbound, "item_id");
        int count = (int) extractJsonLong(inbound, "count", 1L);
        if (count <= 0) {
            count = 1;
        }

        if (!isCraftBridgeEnabled()) {
            sendLine(ch, buildCraftGrantAckJson(sessionId, epoch, txId, itemId, count, false, "disabled"));
            return;
        }
        if (txId.isEmpty() || itemId.isEmpty()) {
            sendLine(ch, buildCraftGrantAckJson(sessionId, epoch, txId, itemId, count, false, "invalid_args"));
            return;
        }

        final int grantCount = Math.min(count, 64);
        try {
            Object mc = getMinecraftInstance();
            if (mc == null) {
                sendLine(ch, buildCraftGrantAckJson(sessionId, epoch, txId, itemId, grantCount, false, "mc_unavailable"));
                return;
            }
            Method exec = resolveMcExecute(mc);
            if (exec == null) {
                sendLine(ch, buildCraftGrantAckJson(sessionId, epoch, txId, itemId, grantCount, false, "execute_unavailable"));
                return;
            }
            exec.invoke(mc, (Runnable) () -> {
                boolean ok = false;
                String reason = "grant_failed";
                try {
                    ok = grantItemToLocalPlayer(mc, itemId, grantCount);
                    reason = ok ? "ok" : "item_or_player_unavailable";
                } catch (Throwable t) {
                    reason = "exception:" + t.getClass().getSimpleName();
                }
                sendLine(ch, buildCraftGrantAckJson(sessionId, epoch, txId, itemId, grantCount, ok, reason));
            });
        } catch (Throwable t) {
            sendLine(ch, buildCraftGrantAckJson(sessionId, epoch, txId, itemId, grantCount, false, "schedule_failed"));
        }
    }

    /**
     * Fabric inbound dispatcher for {@code craft_reserve}, {@code craft_commit}, {@code craft_rollback}.
     */
    public static void handleFabricInbound(SocketChannel ch, String inbound, String sessionId, long epoch) {
        if (ch == null || inbound == null) {
            return;
        }
        String type = extractJsonString(inbound, "type");
        if (!"craft_reserve".equals(type) && !"craft_commit".equals(type) && !"craft_rollback".equals(type)) {
            return;
        }
        String txId = extractJsonString(inbound, "tx_id");
        String ingredientId = extractJsonString(inbound, "item_id");
        int count = (int) extractJsonLong(inbound, "count", 1L);
        if (count <= 0) {
            count = 1;
        }
        String ack = processFabricTransaction(type, txId, ingredientId, count, sessionId, epoch, isCraftBridgeEnabled());
        sendLine(ch, ack);
    }

    private static void sendLine(SocketChannel ch, String msg) {
        try {
            CombinerBusAgent.writeLine(ch, msg);
        } catch (Throwable t) {
            CombinerBusAgent.agentLog("[CraftRegistryBridge] writeLine failed: " + t);
        }
    }

    static String processFabricTransaction(
        String type,
        String txId,
        String ingredientId,
        int count,
        String sessionId,
        long epoch,
        boolean enabled
    ) {
        if (!enabled) {
            return buildCraftReserveAckJson(sessionId, epoch, txId, type, false, "disabled");
        }
        if (txId == null || txId.isEmpty()) {
            return buildCraftReserveAckJson(sessionId, epoch, txId == null ? "" : txId, type, false, "missing_tx_id");
        }

        synchronized (reservationLock) {
            if ("craft_reserve".equals(type)) {
                if (ingredientId == null || ingredientId.isEmpty()) {
                    return buildCraftReserveAckJson(sessionId, epoch, txId, type, false, "missing_item_id");
                }
                if (pendingReservations.containsKey(txId)) {
                    return buildCraftReserveAckJson(sessionId, epoch, txId, type, false, "duplicate_tx");
                }
                if (pendingReservations.size() >= MAX_PENDING_RESERVATIONS) {
                    String oldestKey = pendingReservations.keySet().iterator().next();
                    pendingReservations.remove(oldestKey);
                }
                pendingReservations.put(txId, new Reservation(txId, ingredientId, count, ReservationState.RESERVED));
                return buildCraftReserveAckJson(sessionId, epoch, txId, type, true, "reserved");
            }
            if ("craft_commit".equals(type)) {
                Reservation r = pendingReservations.get(txId);
                if (r == null || r.state != ReservationState.RESERVED) {
                    return buildCraftReserveAckJson(sessionId, epoch, txId, type, false, "not_reserved");
                }
                r.state = ReservationState.COMMITTED;
                pendingReservations.remove(txId);
                return buildCraftReserveAckJson(sessionId, epoch, txId, type, true, "committed");
            }
            if ("craft_rollback".equals(type)) {
                Reservation r = pendingReservations.remove(txId);
                if (r == null) {
                    return buildCraftReserveAckJson(sessionId, epoch, txId, type, false, "not_reserved");
                }
                r.state = ReservationState.ROLLED_BACK;
                return buildCraftReserveAckJson(sessionId, epoch, txId, type, true, "rolled_back");
            }
        }
        return buildCraftReserveAckJson(sessionId, epoch, txId, type, false, "unknown_action");
    }

    public static String buildCraftRegistrySyncJson(
        String sessionId,
        long epoch,
        List<ExportedItem> items,
        List<ExportedRecipe> recipes
    ) {
        StringBuilder sb = new StringBuilder(1024);
        sb.append("{\"type\":\"craft_registry_sync\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\"")
            .append(CombinerBusAgent.escapeJson(sessionId))
            .append("\",\"authority_epoch\":")
            .append(epoch)
            .append(",\"items\":[");
        if (items != null) {
            for (int i = 0; i < items.size(); i++) {
                ExportedItem it = items.get(i);
                if (i > 0) sb.append(',');
                sb.append("{\"id\":\"").append(CombinerBusAgent.escapeJson(it.id))
                    .append("\",\"namespace\":\"").append(CombinerBusAgent.escapeJson(it.namespace))
                    .append("\",\"display_name\":\"").append(CombinerBusAgent.escapeJson(it.displayName))
                    .append("\"}");
            }
        }
        sb.append("],\"recipes\":[");
        if (recipes != null) {
            for (int i = 0; i < recipes.size(); i++) {
                ExportedRecipe r = recipes.get(i);
                if (i > 0) sb.append(',');
                sb.append("{\"id\":\"").append(CombinerBusAgent.escapeJson(r.id))
                    .append("\",\"result_id\":\"").append(CombinerBusAgent.escapeJson(r.resultId))
                    .append("\",\"result_count\":").append(r.resultCount)
                    .append(",\"kind\":\"").append(CombinerBusAgent.escapeJson(r.kind))
                    .append("\",\"ingredients\":[");
                for (int j = 0; j < r.ingredients.size(); j++) {
                    if (j > 0) sb.append(',');
                    sb.append('"').append(CombinerBusAgent.escapeJson(r.ingredients.get(j))).append('"');
                }
                sb.append("]}");
            }
        }
        sb.append("]}\n");
        return sb.toString();
    }

    public static String buildScreenOpenJson(String sessionId, long epoch, boolean open, String screenName) {
        return "{\"type\":\"screen_open\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\""
            + CombinerBusAgent.escapeJson(sessionId)
            + "\",\"authority_epoch\":" + epoch
            + ",\"open\":" + open
            + ",\"screen\":\"" + CombinerBusAgent.escapeJson(screenName == null ? "" : screenName)
            + "\"}\n";
    }

    public static String buildCraftGrantAckJson(
        String sessionId,
        long epoch,
        String txId,
        String itemId,
        int count,
        boolean accepted,
        String reason
    ) {
        return "{\"type\":\"craft_grant_ack\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\""
            + CombinerBusAgent.escapeJson(sessionId)
            + "\",\"authority_epoch\":" + epoch
            + ",\"tx_id\":\"" + CombinerBusAgent.escapeJson(txId == null ? "" : txId)
            + "\",\"item_id\":\"" + CombinerBusAgent.escapeJson(itemId == null ? "" : itemId)
            + "\",\"count\":" + count
            + ",\"accepted\":" + accepted
            + ",\"reason\":\"" + CombinerBusAgent.escapeJson(reason == null ? "" : reason)
            + "\"}\n";
    }

    public static String buildCraftReserveAckJson(
        String sessionId,
        long epoch,
        String txId,
        String action,
        boolean accepted,
        String reason
    ) {
        return "{\"type\":\"craft_reserve_ack\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\""
            + CombinerBusAgent.escapeJson(sessionId)
            + "\",\"authority_epoch\":" + epoch
            + ",\"tx_id\":\"" + CombinerBusAgent.escapeJson(txId == null ? "" : txId)
            + "\",\"action\":\"" + CombinerBusAgent.escapeJson(action == null ? "" : action)
            + "\",\"accepted\":" + accepted
            + ",\"reason\":\"" + CombinerBusAgent.escapeJson(reason == null ? "" : reason)
            + "\"}\n";
    }

    // --- JSON helpers ---

    private static String extractJsonString(String json, String key) {
        if (json == null || key == null) return "";
        String needle = "\"" + key + "\":\"";
        int start = json.indexOf(needle);
        if (start < 0) return "";
        start += needle.length();
        StringBuilder sb = new StringBuilder();
        boolean escape = false;
        for (int i = start; i < json.length(); i++) {
            char c = json.charAt(i);
            if (escape) {
                sb.append(c);
                escape = false;
            } else if (c == '\\') {
                escape = true;
            } else if (c == '"') {
                return sb.toString();
            } else {
                sb.append(c);
            }
        }
        return "";
    }

    private static long extractJsonLong(String json, String key, long defaultVal) {
        if (json == null || key == null) return defaultVal;
        String needle = "\"" + key + "\":";
        int start = json.indexOf(needle);
        if (start < 0) return defaultVal;
        start += needle.length();
        while (start < json.length() && Character.isWhitespace(json.charAt(start))) start++;
        int end = start;
        if (end < json.length() && json.charAt(end) == '-') end++;
        while (end < json.length() && Character.isDigit(json.charAt(end))) end++;
        if (end == start) return defaultVal;
        try {
            return Long.parseLong(json.substring(start, end));
        } catch (NumberFormatException ignored) {
            return defaultVal;
        }
    }

    // --- Reflection helpers (JPMS-safe, cached) ---

    private static ClassLoader getActiveClassLoader() {
        ClassLoader gcl = CombinerBusAgent.getGameClassLoader();
        if (gcl != null) {
            return gcl;
        }
        ClassLoader cl = Thread.currentThread().getContextClassLoader();
        return cl != null ? cl : CraftRegistryBridge.class.getClassLoader();
    }

    private static Class<?> loadClassSafe(ClassLoader cl, String... names) {
        for (String name : names) {
            try {
                return Class.forName(name, false, cl);
            } catch (Throwable ignored) {}
        }
        return null;
    }

    private static Field findField(Class<?> cls, String... names) {
        for (String name : names) {
            try {
                Field f = cls.getDeclaredField(name);
                f.setAccessible(true);
                return f;
            } catch (Throwable ignored) {}
            try {
                Field f = cls.getField(name);
                f.setAccessible(true);
                return f;
            } catch (Throwable ignored) {}
        }
        return null;
    }

    private static Method findMethod(Class<?> cls, Class<?>[] params, String... names) {
        for (String name : names) {
            try {
                Method m = cls.getMethod(name, params);
                m.setAccessible(true);
                return m;
            } catch (Throwable ignored) {}
            try {
                Method m = cls.getDeclaredMethod(name, params);
                m.setAccessible(true);
                return m;
            } catch (Throwable ignored) {}
        }
        return null;
    }

    private static Object getMinecraftInstance() {
        try {
            ClassLoader cl = getActiveClassLoader();
            if (cl != cachedLoader || cachedMcClass == null) {
                cachedLoader = cl;
                cachedMcClass = loadClassSafe(cl, "net.minecraft.client.Minecraft", "net.minecraft.class_310");
                cachedMcGetInstance = null;
                cachedMcPlayer = null;
                cachedMcLevel = null;
                cachedMcScreen = null;
                cachedMcExecute = null;
            }
            if (cachedMcClass == null) return null;
            if (cachedMcGetInstance == null) {
                cachedMcGetInstance = findMethod(cachedMcClass, new Class<?>[0], "getInstance", "method_1551", "m_91087_");
            }
            return cachedMcGetInstance != null ? cachedMcGetInstance.invoke(null) : null;
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static Method resolveMcExecute(Object mc) {
        if (cachedMcExecute == null) {
            cachedMcExecute = findMethod(mc.getClass(), new Class<?>[]{Runnable.class}, "execute", "method_40000", "m_18691_");
        }
        return cachedMcExecute;
    }

    private static Field resolveMcScreen(Object mc) {
        if (cachedMcScreen == null) {
            cachedMcScreen = findField(mc.getClass(), "screen", "field_1755", "f_91080_");
        }
        return cachedMcScreen;
    }

    private static Field resolveMcPlayer(Object mc) {
        if (cachedMcPlayer == null) {
            cachedMcPlayer = findField(mc.getClass(), "player", "field_1724", "f_91074_");
        }
        return cachedMcPlayer;
    }

    private static Field resolveMcLevel(Object mc) {
        if (cachedMcLevel == null) {
            cachedMcLevel = findField(mc.getClass(), "level", "field_1687", "f_91073_");
        }
        return cachedMcLevel;
    }

    private static Object resolveItemRegistry() {
        try {
            ClassLoader cl = getActiveClassLoader();
            if (cachedItemRegistry == null) {
                Class<?> builtIn = loadClassSafe(
                    cl,
                    "net.minecraft.core.registries.BuiltInRegistries",
                    "net.minecraft.class_7923"
                );
                if (builtIn != null) {
                    cachedItemRegistry = findField(builtIn, "ITEM", "field_41178", "f_257033_");
                }
            }
            return cachedItemRegistry != null ? cachedItemRegistry.get(null) : null;
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static List<ExportedItem> collectNonVanillaItems() {
        List<ExportedItem> out = new ArrayList<>();
        try {
            Object itemRegistry = resolveItemRegistry();
            if (itemRegistry == null) return out;
            Method keySetMethod = findMethod(itemRegistry.getClass(), new Class<?>[0], "keySet", "method_10235", "m_6566_");
            if (keySetMethod == null) return out;
            Object keysObj = keySetMethod.invoke(itemRegistry);
            if (!(keysObj instanceof Set<?> keys)) return out;
            for (Object key : keys) {
                if (out.size() >= MAX_EXPORTED_ITEMS) break;
                if (key == null) continue;
                String id = key.toString();
                int colon = id.indexOf(':');
                if (colon <= 0) continue;
                String ns = id.substring(0, colon);
                if ("minecraft".equals(ns)) continue;
                String path = id.substring(colon + 1).replace('_', ' ');
                out.add(new ExportedItem(id, ns, path));
            }
        } catch (Throwable ignored) {}
        return out;
    }

    private static List<ExportedRecipe> collectBasicRecipes(Object mc) {
        List<ExportedRecipe> out = new ArrayList<>();
        try {
            Field levelField = resolveMcLevel(mc);
            if (levelField == null) return out;
            Object level = levelField.get(mc);
            if (level == null) return out;
            Method getRecipeMgr = findMethod(level.getClass(), new Class<?>[0], "getRecipeManager", "method_8433", "m_7465_");
            if (getRecipeMgr == null) return out;
            Object recipeMgr = getRecipeMgr.invoke(level);
            if (recipeMgr == null) return out;
            Method getRecipes = findMethod(recipeMgr.getClass(), new Class<?>[0], "getRecipes", "method_8126", "m_44051_");
            if (getRecipes == null) return out;
            Object recipesObj = getRecipes.invoke(recipeMgr);
            if (!(recipesObj instanceof Collection<?> holders)) return out;

            for (Object holder : holders) {
                if (out.size() >= MAX_EXPORTED_RECIPES) break;
                if (holder == null) continue;
                Method idMethod = findMethod(holder.getClass(), new Class<?>[0], "id", "method_8114", "m_6423_");
                Method valueMethod = findMethod(holder.getClass(), new Class<?>[0], "value");
                Object idObj = idMethod != null ? idMethod.invoke(holder) : null;
                Object recipe = valueMethod != null ? valueMethod.invoke(holder) : holder;
                if (recipe == null) continue;
                String recipeId = idObj != null ? idObj.toString() : "";
                if (recipeId.startsWith("minecraft:")) continue;

                String clsName = recipe.getClass().getSimpleName().toLowerCase();
                String kind;
                if (clsName.contains("shaped")) {
                    kind = "shaped";
                } else if (clsName.contains("shapeless")) {
                    kind = "shapeless";
                } else {
                    continue;
                }
                out.add(new ExportedRecipe(recipeId, recipeId, 1, kind, Collections.emptyList()));
            }
        } catch (Throwable ignored) {}
        return out;
    }

    private static boolean grantItemToLocalPlayer(Object mc, String itemId, int count) {
        try {
            Field playerField = resolveMcPlayer(mc);
            if (playerField == null) return false;
            Object player = playerField.get(mc);
            if (player == null) return false;

            Object itemRegistry = resolveItemRegistry();
            if (itemRegistry == null) return false;

            ClassLoader cl = getActiveClassLoader();
            if (cachedTryParseRl == null) {
                Class<?> rlClass = loadClassSafe(
                    cl,
                    "net.minecraft.resources.ResourceLocation",
                    "net.minecraft.class_2960"
                );
                if (rlClass != null) {
                    cachedTryParseRl = findMethod(rlClass, new Class<?>[]{String.class}, "tryParse", "method_12829", "m_135820_");
                }
            }
            if (cachedTryParseRl == null) return false;
            Object rl = cachedTryParseRl.invoke(null, itemId);
            if (rl == null) return false;

            if (cachedRegistryGetOptional == null) {
                cachedRegistryGetOptional = findMethod(itemRegistry.getClass(), new Class<?>[]{rl.getClass()}, "getOptional", "method_17966", "m_6612_");
            }
            if (cachedRegistryGetOptional == null) return false;
            Object opt = cachedRegistryGetOptional.invoke(itemRegistry, rl);
            if (!(opt instanceof java.util.Optional<?> optionalItem) || optionalItem.isEmpty()) {
                return false;
            }
            Object item = optionalItem.get();

            if (cachedItemStackCtor == null) {
                Class<?> itemLike = loadClassSafe(cl, "net.minecraft.world.level.ItemLike", "net.minecraft.class_1935");
                Class<?> itemStackClass = loadClassSafe(cl, "net.minecraft.world.item.ItemStack", "net.minecraft.class_1799");
                if (itemLike != null && itemStackClass != null) {
                    cachedItemStackCtor = itemStackClass.getConstructor(itemLike, int.class);
                }
            }
            if (cachedItemStackCtor == null) return false;
            Object stack = cachedItemStackCtor.newInstance(item, count);

            Method getInv = findMethod(player.getClass(), new Class<?>[0], "getInventory", "method_31548", "m_150109_");
            if (getInv == null) return false;
            Object inv = getInv.invoke(player);
            if (inv == null) return false;
            Method add = findMethod(inv.getClass(), new Class<?>[]{stack.getClass()}, "add", "method_7394", "m_36054_");
            if (add == null) return false;
            Object added = add.invoke(inv, stack);
            return Boolean.TRUE.equals(added);
        } catch (Throwable ignored) {
            return false;
        }
    }

    /**
     * Lightweight standalone self-test for JSON serialization, fail-closed gate,
     * and Fabric reserve/commit/rollback state transitions.
     */
    public static void main(String[] args) {
        reset();
        // 1. Fail-closed gate default
        if (isCraftBridgeEnabled()) {
            throw new AssertionError("CRAFT_BRIDGE_ENABLED must default to false (fail-closed)");
        }
        String disabledAck = processFabricTransaction("craft_reserve", "tx-0", "minecraft:iron_ingot", 2, "s1", 1L, false);
        if (!disabledAck.contains("\"accepted\":false") || !disabledAck.contains("\"reason\":\"disabled\"")) {
            throw new AssertionError("Expected fail-closed disabled ack, got: " + disabledAck);
        }

        // 2. JSON serialization
        String regJson = buildCraftRegistrySyncJson(
            "s1",
            3L,
            List.of(new ExportedItem("create:brass_ingot", "create", "brass ingot")),
            List.of(new ExportedRecipe("create:crafting/brass", "create:brass_ingot", 1, "shaped", List.of("minecraft:iron_ingot")))
        );
        if (!regJson.contains("\"type\":\"craft_registry_sync\"")
            || !regJson.contains("create:brass_ingot")
            || !regJson.contains("\"kind\":\"shaped\"")) {
            throw new AssertionError("Unexpected craft_registry_sync JSON: " + regJson);
        }

        String screenJson = buildScreenOpenJson("s1", 3L, true, "InventoryScreen");
        if (!screenJson.contains("\"type\":\"screen_open\"") || !screenJson.contains("\"open\":true")) {
            throw new AssertionError("Unexpected screen_open JSON: " + screenJson);
        }

        String grantAck = buildCraftGrantAckJson("s1", 3L, "tx-g", "create:brass_ingot", 1, false, "disabled");
        if (!grantAck.contains("\"type\":\"craft_grant_ack\"") || !grantAck.contains("\"accepted\":false")) {
            throw new AssertionError("Unexpected craft_grant_ack JSON: " + grantAck);
        }

        // 3. Reserve -> duplicate reject -> commit
        String r1 = processFabricTransaction("craft_reserve", "tx-1", "minecraft:iron_ingot", 2, "s1", 3L, true);
        if (!r1.contains("\"accepted\":true") || !r1.contains("\"reason\":\"reserved\"")) {
            throw new AssertionError("Expected reserved, got: " + r1);
        }
        String dup = processFabricTransaction("craft_reserve", "tx-1", "minecraft:iron_ingot", 2, "s1", 3L, true);
        if (!dup.contains("\"accepted\":false") || !dup.contains("\"reason\":\"duplicate_tx\"")) {
            throw new AssertionError("Expected duplicate_tx, got: " + dup);
        }
        String c1 = processFabricTransaction("craft_commit", "tx-1", "minecraft:iron_ingot", 2, "s1", 3L, true);
        if (!c1.contains("\"accepted\":true") || !c1.contains("\"reason\":\"committed\"")) {
            throw new AssertionError("Expected committed, got: " + c1);
        }

        // 4. Reserve -> rollback -> commit fails
        String r2 = processFabricTransaction("craft_reserve", "tx-2", "minecraft:oak_planks", 4, "s1", 3L, true);
        if (!r2.contains("\"accepted\":true")) {
            throw new AssertionError("Expected reserve ok for tx-2, got: " + r2);
        }
        String rb = processFabricTransaction("craft_rollback", "tx-2", "minecraft:oak_planks", 4, "s1", 3L, true);
        if (!rb.contains("\"accepted\":true") || !rb.contains("\"reason\":\"rolled_back\"")) {
            throw new AssertionError("Expected rolled_back, got: " + rb);
        }
        String c2 = processFabricTransaction("craft_commit", "tx-2", "minecraft:oak_planks", 4, "s1", 3L, true);
        if (!c2.contains("\"accepted\":false") || !c2.contains("\"reason\":\"not_reserved\"")) {
            throw new AssertionError("Expected not_reserved after rollback, got: " + c2);
        }

        reset();
        System.out.println("CraftRegistryBridge self-test PASS");
    }
}
