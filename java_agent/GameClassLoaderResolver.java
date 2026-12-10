package com.jvmcombiner.agent;

import java.lang.reflect.Method;

/**
 * Resolves Minecraft and Create classes across Fabric KnotClassLoader / NeoForge ModuleClassLoader
 * boundaries without mutating class bytecode or mod JARs.
 */
public final class GameClassLoaderResolver {
    private static volatile ClassLoader cachedGameClassLoader;

    private GameClassLoaderResolver() {}

    public static void setGameClassLoader(ClassLoader cl) {
        if (cl != null) {
            cachedGameClassLoader = cl;
        }
    }

    public static ClassLoader getGameClassLoader() {
        ClassLoader cl = cachedGameClassLoader;
        if (cl != null) {
            return cl;
        }
        ClassLoader ctx = Thread.currentThread().getContextClassLoader();
        return ctx != null ? ctx : ClassLoader.getSystemClassLoader();
    }

    public static Class<?> resolveClass(String mojangName, String intermediaryName)
        throws ClassNotFoundException {
        ClassLoader cl = getGameClassLoader();
        try {
            return Class.forName(mojangName, false, cl);
        } catch (ClassNotFoundException primary) {
            if (intermediaryName != null && !intermediaryName.isEmpty()) {
                String mapped = tryFabricMapClassName(cl, intermediaryName);
                if (mapped != null && !mapped.isEmpty()) {
                    return Class.forName(mapped, false, cl);
                }
                return Class.forName(intermediaryName, false, cl);
            }
            throw primary;
        }
    }

    private static String tryFabricMapClassName(ClassLoader cl, String intermediaryName) {
        try {
            Class<?> fl = Class.forName("net.fabricmc.loader.api.FabricLoader", false, cl);
            Object inst = fl.getMethod("getInstance").invoke(null);
            if (inst == null) {
                return null;
            }
            Object resolver = fl.getMethod("getMappingResolver").invoke(inst);
            if (resolver == null) {
                return null;
            }
            Method mapClassName = resolver.getClass().getMethod("mapClassName", String.class, String.class);
            Object result = mapClassName.invoke(resolver, "intermediary", intermediaryName);
            return result instanceof String s ? s : null;
        } catch (Throwable ignored) {
            return null;
        }
    }
}
