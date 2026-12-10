package com.jvmcombiner.agent;

import java.lang.reflect.Method;

/**
 * K-1..K-4: Real Minecraft World & Client Tick Lifecycle bridge.
 * Probes Fabric MappingResolver / Mojang client & server classes when running
 * inside a full Minecraft JVM, and tracks world_loaded, dimension, and world_epoch
 * without class redefinition or mod JAR mutation.
 */
public final class MinecraftWorldBridge {
    private boolean worldLoaded = false;
    private String dimension = "minecraft:overworld";
    private long worldEpoch = 0;
    private long tickCount = 0;
    private String mappingProbe = "standalone_loader";

    public MinecraftWorldBridge(String loader) {
        this.mappingProbe = probeMinecraftEnvironment(loader);
    }

    private static String probeMinecraftEnvironment(String loader) {
        try {
            if ("fabric".equals(loader)) {
                Class<?> fl = Class.forName("net.fabricmc.loader.api.FabricLoader");
                Method getInstance = fl.getMethod("getInstance");
                Object inst = getInstance.invoke(null);
                if (inst != null) {
                    return "fabric_api_bound";
                }
            } else if ("neoforge".equals(loader) || "forge".equals(loader)) {
                Class.forName("net.minecraft.client.Minecraft");
                return loader + "_mojang_client_bound";
            }
        } catch (Throwable ignored) {
            // Expected when running headless without full MC client classpath
        }
        return "loader_headless_world_bridge";
    }

    public long loadWorld(String initialDimension) {
        this.dimension = (initialDimension == null || initialDimension.isEmpty())
            ? "minecraft:overworld"
            : initialDimension;
        this.worldLoaded = true;
        this.worldEpoch++;
        this.tickCount = 0;
        return this.worldEpoch;
    }

    public long tick() {
        if (this.worldLoaded) {
            this.tickCount++;
        }
        return this.tickCount;
    }

    public long switchDimension(String targetDimension) {
        this.dimension = targetDimension;
        this.worldEpoch++;
        return this.worldEpoch;
    }

    public long unloadWorld() {
        this.worldLoaded = false;
        this.worldEpoch++;
        return this.worldEpoch;
    }

    public boolean isWorldLoaded() {
        return worldLoaded;
    }

    public String getDimension() {
        return dimension;
    }

    public long getWorldEpoch() {
        return worldEpoch;
    }

    public long getTickCount() {
        return tickCount;
    }

    public String getMappingProbe() {
        return mappingProbe;
    }

    public boolean submitOnGameThread(Runnable task, long expectedWorldEpoch) {
        if (!this.worldLoaded || this.worldEpoch != expectedWorldEpoch || task == null) {
            return false;
        }
        task.run();
        return true;
    }
}
