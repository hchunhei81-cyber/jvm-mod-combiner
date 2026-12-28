package com.jvmcombiner.agent;

import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.channels.SocketChannel;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.LongSupplier;

/**
 * Event-driven & crosshair-hotspot block sync accelerator for Fabric.
 *
 * <p>Complements (does NOT replace) the existing 9x6x9 + {@code BlockState ==}
 * fallback polling loop in {@link CombinerBusAgent}:
 * <ul>
 *   <li>Probes Fabric API {@code PlayerBlockBreakEvents} and {@code UseBlockCallback}
 *       via reflection (fail-soft if Fabric API is absent).</li>
 *   <li>Provides {@link #sampleHotspotBlock} for high-frequency invocation from the
 *       main loop, performing an O(1) {@code BlockState ==} reference check on the
 *       current {@code mc.hitResult} target block (plus its paired bed/door half)
 *       and emitting {@code block_sync} immediately when a change is observed.</li>
 * </ul>
 */
public final class BlockEventSyncBridge {

    private static final AtomicBoolean CALLBACK_PROBE_DONE = new AtomicBoolean(false);
    private static volatile boolean breakEventHooked = false;
    private static volatile boolean useBlockHooked = false;

    /**
     * Tracks hotspot coordinates flagged by Fabric API callbacks so the very next
     * {@link #sampleHotspotBlock} call checks them even if the crosshair moved.
     */
    private static final ConcurrentHashMap<String, int[]> PENDING_CALLBACK_COORDS = new ConcurrentHashMap<>();

    private static volatile Class<?> cachedMcClass;
    private static volatile Class<?> cachedBlockHitResultClass;
    private static volatile Class<?> cachedRegClass;
    private static volatile Object cachedBlockReg;
    private static volatile Constructor<?> cachedBlockPosCtor;
    private static volatile Method cachedGetBlockState;
    private static volatile Method cachedGetBlock;
    private static volatile Method cachedRegGetKey;
    private static volatile Method cachedGetBlockPos;
    private static volatile Method cachedGetX;
    private static volatile Method cachedGetY;
    private static volatile Method cachedGetZ;
    private static final AtomicBoolean HOTSPOT_SAMPLING = new AtomicBoolean(false);

    private BlockEventSyncBridge() {}

    /**
     * Returns whether Fabric API {@code PlayerBlockBreakEvents.AFTER} was hooked.
     */
    public static boolean isBreakEventHooked() {
        return breakEventHooked;
    }

    /**
     * Returns whether Fabric API {@code UseBlockCallback.EVENT} was hooked.
     */
    public static boolean isUseBlockHooked() {
        return useBlockHooked;
    }

    private static Object handleObjectMethod(Object proxy, Method method, Object[] args, String label) {
        if (method.getDeclaringClass() == Object.class) {
            String name = method.getName();
            if ("hashCode".equals(name)) {
                return System.identityHashCode(proxy);
            }
            if ("equals".equals(name)) {
                return args != null && args.length > 0 && proxy == args[0];
            }
            if ("toString".equals(name)) {
                return label;
            }
        }
        return OBJECT_METHOD_UNHANDLED;
    }

    private static final Object OBJECT_METHOD_UNHANDLED = new Object();

    /**
     * Probes for Fabric API block events once and registers lightweight dynamic
     * proxy listeners when available. Safe to call repeatedly; fails soft.
     */
    public static void probeFabricCallbacksOnce() {
        if (!CALLBACK_PROBE_DONE.compareAndSet(false, true)) {
            return;
        }
        try {
            Class<?> breakEventsClass = CombinerBusAgent.findLoadedClass(
                "net.fabricmc.fabric.api.event.player.PlayerBlockBreakEvents",
                "net.fabricmc.fabric.api.event.player.PlayerBlockBreakEvents"
            );
            if (breakEventsClass != null) {
                CombinerBusAgent.ensureModuleAccess(breakEventsClass);
                Field afterField = breakEventsClass.getField("AFTER");
                Object afterEvent = afterField.get(null);
                Class<?> afterIface = CombinerBusAgent.findLoadedClass(
                    "net.fabricmc.fabric.api.event.player.PlayerBlockBreakEvents$After",
                    "net.fabricmc.fabric.api.event.player.PlayerBlockBreakEvents$After"
                );
                if (afterEvent != null && afterIface != null) {
                    InvocationHandler handler = (proxy, method, args) -> {
                        Object objRes = handleObjectMethod(proxy, method, args, "CombinerBlockBreakListener");
                        if (objRes != OBJECT_METHOD_UNHANDLED) return objRes;
                        if (args != null && args.length >= 3) {
                            enqueueCallbackCoordFromPos(args[2]);
                        }
                        return null;
                    };
                    Object listener = Proxy.newProxyInstance(
                        afterIface.getClassLoader(),
                        new Class<?>[]{afterIface},
                        handler
                    );
                    Class<?> eventType = afterField.getType();
                    CombinerBusAgent.ensureModuleAccess(eventType);
                    Method register = eventType.getMethod("register", Object.class);
                    CombinerBusAgent.ensureModuleAccess(register.getDeclaringClass());
                    register.setAccessible(true);
                    register.invoke(afterEvent, listener);
                    breakEventHooked = true;
                }
            }
        } catch (Throwable ignored) {
            breakEventHooked = false;
        }

        try {
            Class<?> useBlockClass = CombinerBusAgent.findLoadedClass(
                "net.fabricmc.fabric.api.event.player.UseBlockCallback",
                "net.fabricmc.fabric.api.event.player.UseBlockCallback"
            );
            if (useBlockClass != null) {
                CombinerBusAgent.ensureModuleAccess(useBlockClass);
                Field eventField = useBlockClass.getField("EVENT");
                Object event = eventField.get(null);
                if (event != null) {
                    InvocationHandler handler = (proxy, method, args) -> {
                        Object objRes = handleObjectMethod(proxy, method, args, "CombinerUseBlockListener");
                        if (objRes != OBJECT_METHOD_UNHANDLED) return objRes;
                        if (args != null && args.length >= 4 && args[3] != null) {
                            Object hitResult = args[3];
                            Object hitPos = CombinerBusAgent.invokeNoArg(hitResult, "getBlockPos", "method_17777");
                            enqueueCallbackCoordFromPos(hitPos);
                            // Right-click placement creates the new block on the clicked face neighbor.
                            if (hitPos != null) {
                                Object dir = CombinerBusAgent.invokeNoArg(hitResult, "getDirection", "method_17780");
                                if (dir != null) {
                                    Object adjPos = CombinerBusAgent.invokeOneArg(hitPos, dir, "relative", "method_10093");
                                    enqueueCallbackCoordFromPos(adjPos);
                                }
                            }
                        }
                        // Return ActionResult.PASS if available via enum constant lookup
                        Class<?> returnType = method.getReturnType();
                        if (returnType.isEnum()) {
                            for (Object c : returnType.getEnumConstants()) {
                                if ("PASS".equals(c.toString())) {
                                    return c;
                                }
                            }
                        }
                        return null;
                    };
                    Object listener = Proxy.newProxyInstance(
                        useBlockClass.getClassLoader(),
                        new Class<?>[]{useBlockClass},
                        handler
                    );
                    Class<?> eventType = eventField.getType();
                    CombinerBusAgent.ensureModuleAccess(eventType);
                    Method register = eventType.getMethod("register", Object.class);
                    CombinerBusAgent.ensureModuleAccess(register.getDeclaringClass());
                    register.setAccessible(true);
                    register.invoke(event, listener);
                    useBlockHooked = true;
                }
            }
        } catch (Throwable ignored) {
            useBlockHooked = false;
        }
    }

    private static void enqueueCallbackCoordFromPos(Object blockPos) {
        if (blockPos == null || PENDING_CALLBACK_COORDS.size() > 64) {
            return;
        }
        try {
            warmBlockPosCtor(blockPos);
            int x = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(blockPos, "getX", "method_10263"));
            int y = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(blockPos, "getY", "method_10264"));
            int z = CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(blockPos, "getZ", "method_10260"));
            PENDING_CALLBACK_COORDS.put(x + "," + y + "," + z, new int[]{x, y, z});
        } catch (Throwable ignored) {
        }
    }

    /**
     * Clears pending callback hotspot coordinates and resets sampling guard on world exit/disconnect.
     */
    public static void reset() {
        PENDING_CALLBACK_COORDS.clear();
        HOTSPOT_SAMPLING.set(false);
    }

    /**
     * High-frequency hotspot sampler called from the Fabric main loop.
     * Schedules a lightweight main-thread check on {@code mc.hitResult} (and any
     * callback-flagged coords) without touching the 9x6x9 fallback scan.
     */
    public static void sampleHotspotBlock(
        SocketChannel ch,
        String sessionId,
        long epoch,
        Map<String, Object> blockStateCache,
        Map<String, String> blockCache,
        LongSupplier nextSeq
    ) {
        if (ch == null || blockStateCache == null || blockCache == null || nextSeq == null) {
            return;
        }
        probeFabricCallbacksOnce();
        if (!HOTSPOT_SAMPLING.compareAndSet(false, true)) {
            return;
        }
        try {
            Class<?> mcClass = cachedMcClass;
            if (mcClass == null) {
                mcClass = CombinerBusAgent.findLoadedClass(
                    "net.minecraft.client.Minecraft", "net.minecraft.class_310"
                );
                if (mcClass != null) cachedMcClass = mcClass;
            }
            if (mcClass == null) {
                HOTSPOT_SAMPLING.set(false);
                return;
            }
            Object mc = CombinerBusAgent.invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) {
                HOTSPOT_SAMPLING.set(false);
                return;
            }
            Runnable task = () -> {
                try {
                    sampleHotspotOnMainThread(mc, ch, sessionId, epoch, blockStateCache, blockCache, nextSeq);
                } finally {
                    HOTSPOT_SAMPLING.set(false);
                }
            };
            CombinerBusAgent.invokeOneArg(mc, task, "execute", "method_40000");
        } catch (Throwable ignored) {
            HOTSPOT_SAMPLING.set(false);
        }
    }

    private static void sampleHotspotOnMainThread(
        Object mc,
        SocketChannel ch,
        String sessionId,
        long epoch,
        Map<String, Object> blockStateCache,
        Map<String, String> blockCache,
        LongSupplier nextSeq
    ) {
        try {
            Object level = CombinerBusAgent.getFieldValue(mc, "level", "field_1687");
            if (level == null) return;

            Class<?> regClass = cachedRegClass;
            if (regClass == null) {
                regClass = CombinerBusAgent.findLoadedClass(
                    "net.minecraft.core.registries.BuiltInRegistries", "net.minecraft.class_7923"
                );
                if (regClass != null) cachedRegClass = regClass;
            }
            if (regClass == null) return;

            Object blockReg = cachedBlockReg;
            if (blockReg == null) {
                blockReg = CombinerBusAgent.getStaticField(regClass, "BLOCK", "field_41175");
                if (blockReg != null) cachedBlockReg = blockReg;
            }
            if (blockReg == null) return;

            StringBuilder batch = null;

            // 1. Crosshair target (mc.hitResult)
            Object hitResult = CombinerBusAgent.getFieldValue(mc, "hitResult", "field_1765");
            if (hitResult != null && isBlockHitResult(hitResult)) {
                Object targetPos = getBlockPosFromHit(hitResult);
                if (targetPos != null) {
                    warmBlockPosCtor(targetPos);
                    int bx = getCoord(targetPos, true, false);
                    int by = getCoord(targetPos, false, true);
                    int bz = getCoord(targetPos, false, false);
                    batch = checkAndEmitCoord(
                        batch, ch, sessionId, epoch, level, blockReg, targetPos, bx, by, bz,
                        blockStateCache, blockCache, nextSeq
                    );
                }
            }

            // 2. Any coordinates flagged by Fabric API callbacks
            if (!PENDING_CALLBACK_COORDS.isEmpty()) {
                for (Map.Entry<String, int[]> entry : PENDING_CALLBACK_COORDS.entrySet()) {
                    if (PENDING_CALLBACK_COORDS.remove(entry.getKey(), entry.getValue())) {
                        int[] c = entry.getValue();
                        Object pos = newBlockPos(null, c[0], c[1], c[2]);
                        if (pos != null) {
                            batch = checkAndEmitCoord(
                                batch, ch, sessionId, epoch, level, blockReg, pos, c[0], c[1], c[2],
                                blockStateCache, blockCache, nextSeq
                            );
                        }
                    }
                }
            }

            if (batch != null && batch.length() > 0) {
                CombinerBusAgent.writeLine(ch, batch.toString());
            }
        } catch (Throwable ignored) {
        }
    }

    /**
     * Pure check helper also exercised by self-tests: performs an O(1) {@code ==}
     * comparison on {@code blockStateCache} and only resolves id/props on change.
     */
    static boolean isStateCacheHit(Map<String, Object> blockStateCache, Map<String, String> blockCache, String key, Object state) {
        return state != null && blockStateCache.get(key) == state && blockCache.containsKey(key);
    }

    private static StringBuilder checkAndEmitCoord(
        StringBuilder batch,
        SocketChannel ch,
        String sessionId,
        long epoch,
        Object level,
        Object blockReg,
        Object pos,
        int bx,
        int by,
        int bz,
        Map<String, Object> blockStateCache,
        Map<String, String> blockCache,
        LongSupplier nextSeq
    ) {
        Object state = invokeGetBlockState(level, pos);
        if (state == null) return batch;

        String ckey = bx + "," + by + "," + bz;
        if (isStateCacheHit(blockStateCache, blockCache, ckey, state)) {
            return batch;
        }

        Object block = invokeGetBlock(state);
        String cid = resolveRegistryKey(blockReg, block, "minecraft:air");
        if ("minecraft:void_air".equals(cid)) return batch;

        String cprops = CombinerBusAgent.serializeBlockStateProps(state);
        String cfull = cprops.isEmpty() ? cid : (cid + "[" + cprops + "]");
        blockStateCache.put(ckey, state);
        String prev = blockCache.put(ckey, cfull);

        if (prev != null && !prev.equals(cfull) && !prev.startsWith("minecraft:void_air")) {
            if (batch == null) batch = new StringBuilder(256);
            appendBlockSync(batch, sessionId, epoch, bx, by, bz, cid, cprops, nextSeq.getAsLong());

            int[] pairOffset = CombinerBusAgent.resolvePairedTwoBlockOffset(cfull);
            if (pairOffset == null) {
                pairOffset = CombinerBusAgent.resolvePairedTwoBlockOffset(prev);
            }
            if (pairOffset != null) {
                int nx = bx + pairOffset[0];
                int ny = by + pairOffset[1];
                int nz = bz + pairOffset[2];
                String nkey = nx + "," + ny + "," + nz;
                Object npos = newBlockPos(pos, nx, ny, nz);
                if (npos != null) {
                    Object nstate = invokeGetBlockState(level, npos);
                    if (nstate != null) {
                        Object nblock = invokeGetBlock(nstate);
                        String nid = resolveRegistryKey(blockReg, nblock, "minecraft:air");
                        if (!"minecraft:void_air".equals(nid)) {
                            String nprops = CombinerBusAgent.serializeBlockStateProps(nstate);
                            String nfull = nprops.isEmpty() ? nid : (nid + "[" + nprops + "]");
                            blockStateCache.put(nkey, nstate);
                            String nprev = blockCache.put(nkey, nfull);
                            if (nprev == null || !nprev.equals(nfull)) {
                                appendBlockSync(batch, sessionId, epoch, nx, ny, nz, nid, nprops, nextSeq.getAsLong());
                            }
                        }
                    }
                }
            }
        }
        return batch;
    }

    private static void appendBlockSync(
        StringBuilder out,
        String sessionId,
        long epoch,
        int bx,
        int by,
        int bz,
        String blockId,
        String props,
        long seq
    ) {
        out.append("{\"type\":\"block_sync\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"")
            .append(escapeJson(sessionId))
            .append("\",\"authority_epoch\":")
            .append(epoch)
            .append(",\"bx\":")
            .append(bx)
            .append(",\"by\":")
            .append(by)
            .append(",\"bz\":")
            .append(bz)
            .append(",\"block_id\":\"")
            .append(escapeJson(blockId))
            .append("\",\"props\":\"")
            .append(escapeJson(props))
            .append("\",\"seq\":")
            .append(seq)
            .append("}\n");
    }

    private static String escapeJson(String s) {
        if (s == null) return "";
        return s.replace("\\", "\\\\").replace("\"", "\\\"");
    }

    private static boolean isBlockHitResult(Object hitResult) {
        Class<?> cls = cachedBlockHitResultClass;
        if (cls == null) {
            cls = CombinerBusAgent.findLoadedClass(
                "net.minecraft.world.phys.BlockHitResult", "net.minecraft.class_3965"
            );
            if (cls != null) cachedBlockHitResultClass = cls;
        }
        if (cls != null) {
            return cls.isInstance(hitResult);
        }
        String name = hitResult.getClass().getName();
        return name.contains("BlockHitResult") || name.contains("class_3965");
    }

    private static Object getBlockPosFromHit(Object hitResult) {
        Method m = cachedGetBlockPos;
        if (m == null || !m.getDeclaringClass().isInstance(hitResult)) {
            m = resolveMethodNoArg(hitResult.getClass(), "getBlockPos", "method_17777");
            if (m != null) cachedGetBlockPos = m;
        }
        if (m != null) {
            try {
                return m.invoke(hitResult);
            } catch (Throwable ignored) {
            }
        }
        return CombinerBusAgent.invokeNoArg(hitResult, "getBlockPos", "method_17777");
    }

    private static int getCoord(Object pos, boolean isX, boolean isY) {
        Method m = isX ? cachedGetX : (isY ? cachedGetY : cachedGetZ);
        if (m == null || !m.getDeclaringClass().isInstance(pos)) {
            if (isX) {
                m = resolveMethodNoArg(pos.getClass(), "getX", "method_10263");
                if (m != null) cachedGetX = m;
            } else if (isY) {
                m = resolveMethodNoArg(pos.getClass(), "getY", "method_10264");
                if (m != null) cachedGetY = m;
            } else {
                m = resolveMethodNoArg(pos.getClass(), "getZ", "method_10260");
                if (m != null) cachedGetZ = m;
            }
        }
        if (m != null) {
            try {
                return CombinerBusAgent.toInt(m.invoke(pos));
            } catch (Throwable ignored) {
            }
        }
        String n1 = isX ? "getX" : (isY ? "getY" : "getZ");
        String n2 = isX ? "method_10263" : (isY ? "method_10264" : "method_10260");
        return CombinerBusAgent.toInt(CombinerBusAgent.invokeNoArg(pos, n1, n2));
    }

    private static Constructor<?> warmBlockPosCtor(Object samplePos) {
        Constructor<?> ctor = cachedBlockPosCtor;
        if (ctor != null) return ctor;
        Class<?> startCls = samplePos != null
            ? samplePos.getClass()
            : CombinerBusAgent.findLoadedClass("net.minecraft.core.BlockPos", "net.minecraft.class_2338");
        for (Class<?> cur = startCls; cur != null && cur != Object.class; cur = cur.getSuperclass()) {
            try {
                CombinerBusAgent.ensureModuleAccess(cur);
                ctor = cur.getConstructor(int.class, int.class, int.class);
                CombinerBusAgent.ensureModuleAccess(ctor.getDeclaringClass());
                ctor.setAccessible(true);
                cachedBlockPosCtor = ctor;
                return ctor;
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static Object newBlockPos(Object samplePos, int x, int y, int z) {
        Constructor<?> ctor = warmBlockPosCtor(samplePos);
        if (ctor != null) {
            try {
                return ctor.newInstance(x, y, z);
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static Object invokeGetBlockState(Object level, Object pos) {
        Method m = cachedGetBlockState;
        if (m == null || !m.getDeclaringClass().isInstance(level)) {
            m = resolveMethodOneArg(level.getClass(), pos, "getBlockState", "method_8320");
            if (m != null) cachedGetBlockState = m;
        }
        if (m != null) {
            try {
                return m.invoke(level, pos);
            } catch (Throwable ignored) {
            }
        }
        return CombinerBusAgent.invokeOneArg(level, pos, "getBlockState", "method_8320");
    }

    private static Object invokeGetBlock(Object state) {
        Method m = cachedGetBlock;
        if (m == null || !m.getDeclaringClass().isInstance(state)) {
            m = resolveMethodNoArg(state.getClass(), "getBlock", "method_26204");
            if (m != null) cachedGetBlock = m;
        }
        if (m != null) {
            try {
                return m.invoke(state);
            } catch (Throwable ignored) {
            }
        }
        return CombinerBusAgent.invokeNoArg(state, "getBlock", "method_26204");
    }

    private static String resolveRegistryKey(Object reg, Object block, String fallback) {
        if (reg == null || block == null) return fallback;
        Method m = cachedRegGetKey;
        if (m == null || !m.getDeclaringClass().isInstance(reg)) {
            m = resolveMethodOneArg(reg.getClass(), block, "getKey", "method_10221");
            if (m != null) cachedRegGetKey = m;
        }
        if (m != null) {
            try {
                Object key = m.invoke(reg, block);
                return key != null ? key.toString() : fallback;
            } catch (Throwable ignored) {
            }
        }
        return CombinerBusAgent.resolveRegistryKey(reg, block, fallback);
    }

    private static Method resolveMethodNoArg(Class<?> cls, String n1, String n2) {
        CombinerBusAgent.ensureModuleAccess(cls);
        for (String name : new String[]{n1, n2}) {
            try {
                Method m = cls.getMethod(name);
                CombinerBusAgent.ensureModuleAccess(m.getDeclaringClass());
                m.setAccessible(true);
                return m;
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static Method resolveMethodOneArg(Class<?> cls, Object arg, String n1, String n2) {
        CombinerBusAgent.ensureModuleAccess(cls);
        for (String name : new String[]{n1, n2}) {
            try {
                for (Method m : cls.getMethods()) {
                    if (m.getName().equals(name) && m.getParameterCount() == 1 && m.getParameterTypes()[0].isInstance(arg)) {
                        CombinerBusAgent.ensureModuleAccess(m.getDeclaringClass());
                        m.setAccessible(true);
                        return m;
                    }
                }
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    /**
     * Built-in self-test verifying the O(1) {@code BlockState ==} cache hit check,
     * dynamic proxy {@code Object} method handling, {@code newBlockPos} warm-up,
     * and safe callback probe behavior without a live Minecraft runtime.
     */
    public static final class DummyBlockPos {
        public final int x, y, z;
        public DummyBlockPos(int x, int y, int z) { this.x = x; this.y = y; this.z = z; }
        public int getX() { return x; }
        public int getY() { return y; }
        public int getZ() { return z; }
    }

    public static void main(String[] args) throws Exception {
        ConcurrentHashMap<String, Object> stateCache = new ConcurrentHashMap<>();
        ConcurrentHashMap<String, String> strCache = new ConcurrentHashMap<>();
        Object s1 = new Object();
        Object s2 = new Object();
        String key = "10,64,-5";

        if (isStateCacheHit(stateCache, strCache, key, s1)) {
            throw new AssertionError("Empty cache must miss");
        }
        stateCache.put(key, s1);
        strCache.put(key, "minecraft:stone");
        if (!isStateCacheHit(stateCache, strCache, key, s1)) {
            throw new AssertionError("Same BlockState reference must hit");
        }
        if (isStateCacheHit(stateCache, strCache, key, s2)) {
            throw new AssertionError("Different BlockState reference must miss");
        }

        // Verify Proxy Object methods (hashCode/equals/toString) never return null / throw NPE
        Method hashCodeMethod = Object.class.getMethod("hashCode");
        Method equalsMethod = Object.class.getMethod("equals", Object.class);
        Method toStringMethod = Object.class.getMethod("toString");
        Object fakeProxy = new Object();
        Object hc = handleObjectMethod(fakeProxy, hashCodeMethod, null, "TestListener");
        if (!(hc instanceof Integer) || ((Integer) hc) != System.identityHashCode(fakeProxy)) {
            throw new AssertionError("handleObjectMethod hashCode mismatch");
        }
        if (!Boolean.TRUE.equals(handleObjectMethod(fakeProxy, equalsMethod, new Object[]{fakeProxy}, "TestListener"))) {
            throw new AssertionError("handleObjectMethod equals(self) must be true");
        }
        if (!Boolean.FALSE.equals(handleObjectMethod(fakeProxy, equalsMethod, new Object[]{new Object()}, "TestListener"))) {
            throw new AssertionError("handleObjectMethod equals(other) must be false");
        }
        if (!"TestListener".equals(handleObjectMethod(fakeProxy, toStringMethod, null, "TestListener"))) {
            throw new AssertionError("handleObjectMethod toString mismatch");
        }

        // Verify callback enqueue warms cachedBlockPosCtor so newBlockPos(null, ...) works
        DummyBlockPos sample = new DummyBlockPos(1, 2, 3);
        enqueueCallbackCoordFromPos(sample);
        Object rebuilt = newBlockPos(null, 4, 5, 6);
        if (!(rebuilt instanceof DummyBlockPos) || ((DummyBlockPos) rebuilt).x != 4 || ((DummyBlockPos) rebuilt).y != 5 || ((DummyBlockPos) rebuilt).z != 6) {
            throw new AssertionError("newBlockPos(null, 4, 5, 6) failed after enqueue warm-up");
        }

        probeFabricCallbacksOnce();
        reset();
        System.out.println("BlockEventSyncBridge self-test PASSED (breakHooked="
            + breakEventHooked + ", useHooked=" + useBlockHooked + ")");
    }
}
