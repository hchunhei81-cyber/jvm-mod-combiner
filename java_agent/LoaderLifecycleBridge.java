package com.jvmcombiner.agent;

import java.util.List;
import java.util.Map;

/**
 * J-1..J-4: Read-only Loader lifecycle detector and binding descriptor.
 * Inspects Fabric Loader, NeoForge FML, and Forge ModLauncher classes without
 * class redefinition, retransformation, or mod JAR mutation.
 */
public final class LoaderLifecycleBridge {
    public record BindingResult(
        String loader,
        String detectedClass,
        boolean loaderPresent,
        String sessionId,
        long pid
    ) {
        public String toLoaderBoundJson() {
            return String.format(
                "{\"kind\":\"loader_bound\",\"loader\":\"%s\",\"session_id\":\"%s\",\"pid\":%d,\"detected_class\":\"%s\",\"loader_present\":%s}",
                escapeJson(loader),
                escapeJson(sessionId),
                pid,
                escapeJson(detectedClass),
                loaderPresent ? "true" : "false"
            );
        }
    }

    private static final Map<String, List<String>> LOADER_PROBES = Map.of(
        "fabric", List.of(
            "net.fabricmc.loader.impl.FabricLoaderImpl",
            "net.fabricmc.loader.api.FabricLoader",
            "net.fabricmc.loader.impl.launch.knot.KnotClient"
        ),
        "neoforge", List.of(
            "net.neoforged.fml.loading.FMLLoader",
            "net.neoforged.fml.ModList",
            "net.neoforged.neoforge.common.NeoForge"
        ),
        "forge", List.of(
            "net.minecraftforge.fml.loading.FMLLoader",
            "cpw.mods.modlauncher.Launcher",
            "net.minecraftforge.common.MinecraftForge"
        )
    );

    private LoaderLifecycleBridge() {}

    public static BindingResult detectAndBind(String loader, String sessionId) {
        long pid = ProcessHandle.current().pid();
        List<String> candidates = LOADER_PROBES.getOrDefault(loader, List.of());
        ClassLoader cl = Thread.currentThread().getContextClassLoader();
        if (cl == null) {
            cl = ClassLoader.getSystemClassLoader();
        }
        for (String cls : candidates) {
            try {
                Class.forName(cls, false, cl);
                return new BindingResult(loader, cls, true, sessionId, pid);
            } catch (ClassNotFoundException | LinkageError ignored) {
                // Try next loader probe class
            }
        }
        return new BindingResult(loader, "none", false, sessionId, pid);
    }

    static String escapeJson(String s) {
        if (s == null) {
            return "";
        }
        return s.replace("\\", "\\\\").replace("\"", "\\\"");
    }
}
