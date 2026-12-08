package com.jvmcombiner.agent;

import java.io.IOException;
import java.lang.instrument.Instrumentation;
import java.net.StandardProtocolFamily;
import java.net.UnixDomainSocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.SocketChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.Map;

/**
 * Stage I Java 21 Agent (Fabric / NeoForge / Forge).
 * Read-only with respect to original mod JARs and host AX windows.
 * Uses Java 21 standard UnixDomainSocketAddress for Rust DataBus IPC.
 */
public final class CombinerBusAgent {
    private CombinerBusAgent() {}

    private static volatile String activeLoader = "unknown";
    private static volatile String activeBusSocket = "";
    private static volatile String activeSessionId = "unknown";
    private static volatile String activeMode = "handshake";
    private static volatile LoaderLifecycleBridge.BindingResult activeBinding;

    public static void premain(String agentArgs, Instrumentation inst) {
        Map<String, String> args = parseArgs(agentArgs);
        activeLoader = args.getOrDefault("loader", "unknown");
        activeBusSocket = args.getOrDefault("bus", "");
        activeSessionId = args.getOrDefault("session", "unknown");
        activeMode = args.getOrDefault("mode", "handshake");
        activeBinding = LoaderLifecycleBridge.detectAndBind(activeLoader, activeSessionId);

        if (activeBusSocket.isEmpty()) {
            System.err.println("[CombinerBusAgent] Missing bus socket path for loader=" + activeLoader);
            return;
        }
        if ("loop".equals(activeMode)) {
            // Persistent UDS event loop will be started by main() / runtime thread
            return;
        }
        if ("graphical".equals(activeMode)) {
            Thread loopThread = new Thread(() -> {
                try {
                    LoaderLifecycleBridge.BindingResult binding = activeBinding != null
                        ? activeBinding
                        : LoaderLifecycleBridge.detectAndBind(activeLoader, activeSessionId);
                    new LoaderRuntimeLoop(activeLoader, activeSessionId, Path.of(activeBusSocket), binding).run();
                } catch (IOException e) {
                    System.err.println("[CombinerBusAgent] Graphical UDS loop ended for " + activeLoader + ": " + e.getMessage());
                }
            }, "CombinerBusAgent-Loop");
            loopThread.setDaemon(true);
            loopThread.start();
            return;
        }
        try {
            sendHandshake(Path.of(activeBusSocket), activeLoader, activeSessionId);
        } catch (IOException e) {
            System.err.println("[CombinerBusAgent] Handshake failed for " + activeLoader + ": " + e.getMessage());
        }
    }

    public static void main(String[] cliArgs) {
        if (cliArgs != null && cliArgs.length > 0 && "handshake".equals(activeMode)) {
            String joined = String.join(",", cliArgs);
            if (!joined.isBlank() && activeBusSocket.isEmpty()) {
                premain(joined, null);
            }
        }
        if ("loop".equals(activeMode) && !activeBusSocket.isEmpty()) {
            try {
                LoaderLifecycleBridge.BindingResult binding = activeBinding != null
                    ? activeBinding
                    : LoaderLifecycleBridge.detectAndBind(activeLoader, activeSessionId);
                new LoaderRuntimeLoop(activeLoader, activeSessionId, Path.of(activeBusSocket), binding).run();
            } catch (IOException e) {
                System.err.println("[CombinerBusAgent] Runtime loop failed for " + activeLoader + ": " + e.getMessage());
                System.exit(1);
            }
        }
    }

    static Map<String, String> parseArgs(String raw) {
        Map<String, String> map = new HashMap<>();
        if (raw == null || raw.isBlank()) {
            return map;
        }
        for (String part : raw.split(",")) {
            int eq = part.indexOf('=');
            if (eq > 0 && eq + 1 < part.length()) {
                map.put(part.substring(0, eq).trim(), part.substring(eq + 1).trim());
            }
        }
        return map;
    }

    static void sendHandshake(Path socketPath, String loader, String sessionId) throws IOException {
        UnixDomainSocketAddress addr = UnixDomainSocketAddress.of(socketPath);
        try (SocketChannel ch = SocketChannel.open(StandardProtocolFamily.UNIX)) {
            ch.connect(addr);
            String msg = String.format(
                "{\"kind\":\"agent_handshake\",\"loader\":\"%s\",\"session_id\":\"%s\",\"pid\":%d}%n",
                loader,
                sessionId,
                ProcessHandle.current().pid()
            );
            ByteBuffer buf = ByteBuffer.wrap(msg.getBytes(StandardCharsets.UTF_8));
            while (buf.hasRemaining()) {
                ch.write(buf);
            }
        }
    }
}
