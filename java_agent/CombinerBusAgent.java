package com.jvmcombiner.agent;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStream;
import java.lang.instrument.Instrumentation;
import java.net.StandardProtocolFamily;
import java.net.UnixDomainSocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.Channels;
import java.nio.channels.SocketChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.CodeSource;
import java.security.MessageDigest;
import java.util.HashMap;
import java.util.Map;

/**
 * Stage I Java 21 Agent (Fabric / NeoForge / Forge).
 * Read-only with respect to original mod JARs and host AX windows.
 * Uses Java 21 standard UnixDomainSocketAddress for Rust DataBus IPC.
 */
public final class CombinerBusAgent {
    private CombinerBusAgent() {}

    public static final String AGENT_VERSION = "1.2.0";
    public static final String BUILD_ID = "jvm-combiner-agent-v2";
    public static final int PROTOCOL_VERSION = 2;

    private static volatile String activeLoader = "unknown";
    private static volatile String activeBusSocket = "";
    private static volatile String activeSessionId = "unknown";
    private static volatile String activeMode = "handshake";
    private static volatile Instrumentation savedInst = null;
    private static final java.util.concurrent.ConcurrentHashMap<String, Class<?>> CLASS_CACHE = new java.util.concurrent.ConcurrentHashMap<>();
    private static volatile long activeEpoch = 1L;
    private static volatile String activeGenerationId = "";
    private static volatile String activeManifestSha256 = "";
    private static volatile LoaderLifecycleBridge.BindingResult activeBinding;
    private static volatile long mirrorDiagCount = 0L;
    private static final java.util.concurrent.atomic.AtomicBoolean playerApplyScheduled = new java.util.concurrent.atomic.AtomicBoolean(false);
    private static volatile String latestPlayerWorldId = "";
    private static volatile double latestPlayerX = 0.0;
    private static volatile double latestPlayerY = 64.0;
    private static volatile double latestPlayerZ = 0.0;
    private static volatile float latestPlayerYaw = 0.0f;
    private static volatile float latestPlayerPitch = 0.0f;
    private static volatile boolean latestPlayerAlive = true;
    private static volatile long latestPlayerSeq = 0L;
    private static volatile boolean neoforgeInWorld = false;
    private static volatile long neoforgeRecvPlayerCount = 0L;

    public static void premain(String agentArgs, Instrumentation inst) {
        savedInst = inst;
        Map<String, String> args = parseArgs(agentArgs);
        activeLoader = args.getOrDefault("loader", envOrDefault("JVM_COMBINER_LOADER", "unknown"));
        activeBusSocket = args.getOrDefault("bus", envOrDefault("JVM_COMBINER_BUS_SOCKET", ""));
        activeSessionId = args.getOrDefault("session", envOrDefault("JVM_COMBINER_SESSION_ID", "unknown"));
        activeMode = args.getOrDefault("mode", "handshake");
        activeGenerationId = args.getOrDefault("generation", envOrDefault("JVM_COMBINER_GENERATION_ID", ""));
        activeManifestSha256 = args.getOrDefault("manifest_sha256", envOrDefault("JVM_COMBINER_MANIFEST_SHA256", ""));
        try {
            activeEpoch = Long.parseLong(args.getOrDefault("epoch", envOrDefault("JVM_COMBINER_AUTHORITY_EPOCH", "1")));
        } catch (NumberFormatException ignored) {
            activeEpoch = 1L;
        }
        activeBinding = LoaderLifecycleBridge.detectAndBind(activeLoader, activeSessionId);

        if (activeBusSocket.isEmpty()) {
            System.err.println("[CombinerBusAgent] Missing bus socket path for loader=" + activeLoader);
            return;
        }
        if ("loop".equals(activeMode)) {
            // Persistent UDS event loop will be started by main() / runtime thread
            return;
        }
        if ("fusion".equals(activeMode)) {
            Thread helloThread = new Thread(CombinerBusAgent::runFusionHelloLoop, "CombinerBusAgent-FusionHello");
            helloThread.setDaemon(true);
            helloThread.start();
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

    private static String envOrDefault(String name, String fallback) {
        String val = System.getenv(name);
        return (val != null && !val.isBlank()) ? val.trim() : fallback;
    }

    static String computeSelfJarSha256() {
        try {
            CodeSource cs = CombinerBusAgent.class.getProtectionDomain().getCodeSource();
            if (cs == null || cs.getLocation() == null) {
                return "unknown";
            }
            Path loc = Path.of(cs.getLocation().toURI());
            if (!Files.isRegularFile(loc)) {
                return "classes-dir";
            }
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            byte[] buf = new byte[8192];
            try (InputStream in = Files.newInputStream(loc)) {
                int n;
                while ((n = in.read(buf)) > 0) {
                    md.update(buf, 0, n);
                }
            }
            byte[] digest = md.digest();
            StringBuilder sb = new StringBuilder(digest.length * 2);
            for (byte b : digest) {
                sb.append(String.format("%02x", b));
            }
            return sb.toString();
        } catch (Exception e) {
            return "unknown";
        }
    }

    static String buildHelloJson(String loader, String sessionId) {
        String genField = activeGenerationId.isEmpty()
            ? ""
            : String.format(",\"generation_id\":\"%s\"", escapeJson(activeGenerationId));
        String manField = activeManifestSha256.isEmpty()
            ? ""
            : String.format(",\"manifest_sha256\":\"%s\"", escapeJson(activeManifestSha256));
        return String.format(
            "{\"type\":\"agent_hello\",\"kind\":\"agent_handshake\",\"broadcast\":true," +
            "\"loader\":\"%s\",\"session_id\":\"%s\",\"pid\":%d,\"authority_epoch\":%d," +
            "\"agent_version\":\"%s\",\"build_id\":\"%s\",\"protocol_version\":%d,\"agent_sha256\":\"%s\"%s%s}",
            escapeJson(loader),
            escapeJson(sessionId),
            ProcessHandle.current().pid(),
            activeEpoch,
            AGENT_VERSION,
            BUILD_ID,
            PROTOCOL_VERSION,
            escapeJson(computeSelfJarSha256()),
            genField,
            manField
        );
    }

    private static String escapeJson(String s) {
        if (s == null) return "";
        return s.replace("\\", "\\\\").replace("\"", "\\\"");
    }

    private static void runFusionHelloLoop() {
        Path socketPath = Path.of(activeBusSocket);
        UnixDomainSocketAddress addr = UnixDomainSocketAddress.of(socketPath);
        while (true) {
            try (SocketChannel ch = SocketChannel.open(StandardProtocolFamily.UNIX)) {
                ch.connect(addr);
                String payload = buildHelloJson(activeLoader, activeSessionId) + "\n";
                ByteBuffer buf = ByteBuffer.wrap(payload.getBytes(StandardCharsets.UTF_8));
                while (buf.hasRemaining()) {
                    ch.write(buf);
                }
                BufferedReader reader = new BufferedReader(Channels.newReader(ch, StandardCharsets.UTF_8));
                String line = reader.readLine();
                if (line != null && line.contains("agent_hello_ack")) {
                    System.err.println("[CombinerBusAgent][" + activeLoader + "] Connected to DataBus (session=" + activeSessionId + " epoch=" + activeEpoch + ")");
                    ch.configureBlocking(false);
                    long lastPlayerSeq = 0L;
                    long fabricSeq = 0L;
                    long entitySeq = 0L;
                    long tickCount = 0L;
                    boolean fabricInWorld = false;
                    Map<String, String> fabricTrackedEntities = new HashMap<>();
                    Map<String, Long> neoforgeEntityLastSeq = new java.util.concurrent.ConcurrentHashMap<>();
                    Map<String, Integer> neoforgeMirrorEntityIds = new java.util.concurrent.ConcurrentHashMap<>();
                    int[] nextMirrorEntityId = new int[]{-1000001};
                    StringBuilder readBuf = new StringBuilder();
                    ByteBuffer inBuf = ByteBuffer.allocate(8192);
                    while (ch.isOpen()) {
                        int reads = 0;
                        boolean eof = false;
                        while (reads++ < 64) {
                            inBuf.clear();
                            int n = ch.read(inBuf);
                            if (n < 0) {
                                eof = true;
                                break;
                            }
                            if (n == 0) {
                                break;
                            }
                            inBuf.flip();
                            readBuf.append(StandardCharsets.UTF_8.decode(inBuf));
                            int nl;
                            while ((nl = readBuf.indexOf("\n")) >= 0) {
                                String inbound = readBuf.substring(0, nl).trim();
                                readBuf.delete(0, nl + 1);
                                if ("neoforge".equals(activeLoader)) {
                                    try {
                                        lastPlayerSeq = handleNeoForgeInbound(
                                            ch,
                                            inbound,
                                            lastPlayerSeq,
                                            neoforgeEntityLastSeq,
                                            neoforgeMirrorEntityIds,
                                            nextMirrorEntityId
                                        );
                                    } catch (Throwable t) {
                                        System.err.println("[CombinerBusAgent][NeoForgeMirror] inbound error: " + t);
                                    }
                                }
                            }
                        }
                        if (eof) {
                            System.err.println("[CombinerBusAgent] DataBus EOF for loader=" + activeLoader + ", reconnecting...");
                            break;
                        }
                        if ("fabric".equals(activeLoader)) {
                            String syncMsg = sampleFabricPlayerSync(++fabricSeq);
                            if (syncMsg != null) {
                                fabricInWorld = true;
                                writeLine(ch, syncMsg);
                                if (tickCount % 2 == 0) {
                                    entitySeq = sampleAndSendFabricEntities(ch, entitySeq, fabricTrackedEntities);
                                }
                            } else {
                                fabricSeq--;
                                if (fabricInWorld) {
                                    fabricInWorld = false;
                                    fabricTrackedEntities.clear();
                                    String leaveMsg = String.format(
                                        "{\"type\":\"player_leave\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"seq\":%d}\n",
                                        escapeJson(activeSessionId),
                                        activeEpoch,
                                        ++fabricSeq
                                    );
                                    writeLine(ch, leaveMsg);
                                }
                            }
                        }
                        tickCount++;
                        try {
                            Thread.sleep(50L);
                        } catch (InterruptedException ignored) {
                            return;
                        }
                    }
                }
            } catch (IOException ignored) {
            } catch (Throwable t) {
                System.err.println("[CombinerBusAgent] Loop error for loader=" + activeLoader + ": " + t);
            }
            try {
                Thread.sleep(200L);
            } catch (InterruptedException ignored) {
                return;
            }
        }
    }

    public static void main(String[] cliArgs) {
        if (cliArgs != null && cliArgs.length > 0 && "handshake".equals(activeMode)) {
            String joined = String.join(",", cliArgs);
            if (!joined.isBlank() && activeBusSocket.isEmpty()) {
                premain(joined, null);
            }
        }
        if ("fusion".equals(activeMode) && !activeBusSocket.isEmpty()) {
            try {
                while (System.in.read() != -1) {
                    // Keep standalone test JVM alive while daemon CombinerBusAgent-FusionHello runs
                }
            } catch (IOException ignored) {
            }
            return;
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
            String msg = buildHelloJson(loader, sessionId) + "\n";
            ByteBuffer buf = ByteBuffer.wrap(msg.getBytes(StandardCharsets.UTF_8));
            while (buf.hasRemaining()) {
                ch.write(buf);
            }
        }
    }

    private static void writeLine(SocketChannel ch, String line) throws IOException {
        synchronized (ch) {
            ByteBuffer buf = ByteBuffer.wrap(line.getBytes(StandardCharsets.UTF_8));
            while (buf.hasRemaining()) {
                ch.write(buf);
            }
        }
    }

    private static long handleNeoForgeInbound(
        SocketChannel ch,
        String inbound,
        long lastPlayerSeq,
        Map<String, Long> entityLastSeq,
        Map<String, Integer> mirrorEntityIds,
        int[] nextMirrorEntityId
    ) throws IOException {
        if (!inbound.contains("\"loader\":\"fabric\"")) return lastPlayerSeq;
        long epoch = extractJsonLong(inbound, "authority_epoch", -1L);
        String sess = extractJsonString(inbound, "session_id");
        if (epoch <= 0 || epoch > activeEpoch || !activeSessionId.equals(sess)) return lastPlayerSeq;

        if (inbound.contains("\"type\":\"player_sync\"")) {
            long seq = extractJsonLong(inbound, "seq", -1L);
            if (seq <= lastPlayerSeq) return lastPlayerSeq;
            long rc = ++neoforgeRecvPlayerCount;
            if (rc == 1 || rc % 100 == 0) {
                System.err.println("[CombinerBusAgent][NeoForge] Recv player_sync seq=" + seq + " inWorld=" + neoforgeInWorld);
            }
            String worldId = extractJsonString(inbound, "world_id");
            double x = extractJsonDouble(inbound, "x", 0.0);
            double y = extractJsonDouble(inbound, "y", 64.0);
            double z = extractJsonDouble(inbound, "z", 0.0);
            float yaw = (float) extractJsonDouble(inbound, "yaw", 0.0);
            float pitch = (float) extractJsonDouble(inbound, "pitch", 0.0);
            boolean alive = !inbound.contains("\"alive\":false");
            applyNeoForgePlayerMirrorAndAck(ch, seq, worldId, x, y, z, yaw, pitch, alive);
            return seq;
        } else if (inbound.contains("\"type\":\"player_leave\"")) {
            clearNeoForgeMirrorEntities(mirrorEntityIds);
            entityLastSeq.clear();
            return lastPlayerSeq;
        } else if (inbound.contains("\"type\":\"monster_spawn\"")
                || inbound.contains("\"type\":\"monster_update\"")
                || inbound.contains("\"type\":\"monster_remove\"")) {
            if (!neoforgeInWorld) {
                return lastPlayerSeq;
            }
            String entityId = extractJsonString(inbound, "entity_id");
            long seq = extractJsonLong(inbound, "seq", -1L);
            if (entityId.isEmpty() || seq <= entityLastSeq.getOrDefault(entityId, 0L)) {
                return lastPlayerSeq;
            }
            if (inbound.contains("\"type\":\"monster_remove\"")) {
                entityLastSeq.put(entityId, seq);
                removeNeoForgeMirrorEntityAndAck(ch, seq, entityId, mirrorEntityIds);
            } else {
                String entityType = extractJsonString(inbound, "entity_type");
                String worldId = extractJsonString(inbound, "world_id");
                double x = extractJsonDouble(inbound, "x", 0.0);
                double y = extractJsonDouble(inbound, "y", 64.0);
                double z = extractJsonDouble(inbound, "z", 0.0);
                float yaw = (float) extractJsonDouble(inbound, "yaw", 0.0);
                float pitch = (float) extractJsonDouble(inbound, "pitch", 0.0);
                float hp = (float) extractJsonDouble(inbound, "hp", 20.0);
                upsertNeoForgeMirrorEntityAndAck(
                    ch,
                    seq,
                    entityId,
                    entityType,
                    worldId,
                    x,
                    y,
                    z,
                    yaw,
                    pitch,
                    hp,
                    entityLastSeq,
                    mirrorEntityIds,
                    nextMirrorEntityId
                );
            }
        }
        return lastPlayerSeq;
    }

    private static String sampleFabricPlayerSync(long seq) {
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return null;
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return null;
            Object player = getFieldValue(mc, "player", "field_1724");
            Object level = getFieldValue(mc, "level", "field_1687");
            if (player == null || level == null) return null;

            Object uuidObj = invokeNoArg(player, "getStringUUID", "method_5845");
            if (uuidObj == null) {
                Object u = invokeNoArg(player, "getUUID", "method_5667");
                uuidObj = u != null ? u.toString() : "unknown";
            }
            double x = toDouble(invokeNoArg(player, "getX", "method_23317"));
            double y = toDouble(invokeNoArg(player, "getY", "method_23318"));
            double z = toDouble(invokeNoArg(player, "getZ", "method_23321"));
            float yaw = toFloat(invokeNoArg(player, "getYRot", "method_36454"));
            float pitch = toFloat(invokeNoArg(player, "getXRot", "method_36455"));
            boolean onGround = Boolean.TRUE.equals(invokeNoArg(player, "onGround", "method_24828"));
            boolean alive = !Boolean.FALSE.equals(invokeNoArg(player, "isAlive", "method_5805"));
            double vx = 0.0, vy = 0.0, vz = 0.0;
            Object vel = invokeNoArg(player, "getDeltaMovement", "method_18798");
            if (vel != null) {
                vx = toDouble(getFieldValue(vel, "x", "field_1352"));
                vy = toDouble(getFieldValue(vel, "y", "field_1351"));
                vz = toDouble(getFieldValue(vel, "z", "field_1350"));
            }
            String worldId = extractWorldId(mc, level);

            return String.format(java.util.Locale.ROOT,
                "{\"type\":\"player_sync\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"world_id\":\"%s\",\"player_uuid\":\"%s\",\"x\":%.4f,\"y\":%.4f,\"z\":%.4f,\"yaw\":%.2f,\"pitch\":%.2f,\"vx\":%.4f,\"vy\":%.4f,\"vz\":%.4f,\"on_ground\":%s,\"alive\":%s,\"seq\":%d,\"ts_ms\":%d}\n",
                escapeJson(activeSessionId),
                activeEpoch,
                escapeJson(worldId),
                escapeJson(String.valueOf(uuidObj)),
                x, y, z, yaw, pitch, vx, vy, vz, onGround, alive, seq, System.currentTimeMillis()
            );
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static long sampleAndSendFabricEntities(SocketChannel ch, long entitySeq, Map<String, String> tracked) {
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return entitySeq;
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return entitySeq;
            Object player = getFieldValue(mc, "player", "field_1724");
            Object level = getFieldValue(mc, "level", "field_1687");
            if (player == null || level == null) return entitySeq;

            Class<?> livingClass = findLoadedClass("net.minecraft.world.entity.LivingEntity", "net.minecraft.class_1309");
            if (livingClass == null) return entitySeq;
            Object entitiesObj = invokeNoArg(level, "entitiesForRendering", "method_18112");
            if (!(entitiesObj instanceof Iterable<?> iterable)) return entitySeq;

            double px = toDouble(invokeNoArg(player, "getX", "method_23317"));
            double py = toDouble(invokeNoArg(player, "getY", "method_23318"));
            double pz = toDouble(invokeNoArg(player, "getZ", "method_23321"));
            String worldId = extractWorldId(mc, level);

            Map<String, String> current = new HashMap<>();
            int count = 0;
            for (Object e : iterable) {
                if (e == null || e == player || !livingClass.isInstance(e)) continue;
                if (Boolean.FALSE.equals(invokeNoArg(e, "isAlive", "method_5805"))) continue;
                double ex = toDouble(invokeNoArg(e, "getX", "method_23317"));
                double ey = toDouble(invokeNoArg(e, "getY", "method_23318"));
                double ez = toDouble(invokeNoArg(e, "getZ", "method_23321"));
                double dx = ex - px, dy = ey - py, dz = ez - pz;
                if (dx * dx + dy * dy + dz * dz > 64.0 * 64.0) continue;
                if (++count > 64) break;

                Object uuidObj = invokeNoArg(e, "getStringUUID", "method_5845");
                if (uuidObj == null) {
                    Object u = invokeNoArg(e, "getUUID", "method_5667");
                    if (u == null) continue;
                    uuidObj = u.toString();
                }
                String eid = String.valueOf(uuidObj);
                String etype = resolveEntityTypeId(e);
                float yaw = toFloat(invokeNoArg(e, "getYRot", "method_36454"));
                float pitch = toFloat(invokeNoArg(e, "getXRot", "method_36455"));
                float hp = toFloat(invokeNoArg(e, "getHealth", "method_6032"));
                float maxHp = toFloat(invokeNoArg(e, "getMaxHealth", "method_6063"));
                String sig = String.format(java.util.Locale.ROOT, "%.2f,%.2f,%.2f,%.1f,%.1f,%.1f", ex, ey, ez, yaw, pitch, hp);
                current.put(eid, sig);

                String prevSig = tracked.get(eid);
                if (prevSig == null) {
                    entitySeq++;
                    String msg = String.format(java.util.Locale.ROOT,
                        "{\"type\":\"monster_spawn\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"world_id\":\"%s\",\"entity_id\":\"%s\",\"entity_type\":\"%s\",\"x\":%.4f,\"y\":%.4f,\"z\":%.4f,\"yaw\":%.2f,\"pitch\":%.2f,\"hp\":%.2f,\"max_hp\":%.2f,\"seq\":%d}\n",
                        escapeJson(activeSessionId), activeEpoch, escapeJson(worldId), escapeJson(eid), escapeJson(etype),
                        ex, ey, ez, yaw, pitch, hp, maxHp, entitySeq
                    );
                    writeLine(ch, msg);
                } else if (!prevSig.equals(sig)) {
                    entitySeq++;
                    String msg = String.format(java.util.Locale.ROOT,
                        "{\"type\":\"monster_update\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"world_id\":\"%s\",\"entity_id\":\"%s\",\"entity_type\":\"%s\",\"x\":%.4f,\"y\":%.4f,\"z\":%.4f,\"yaw\":%.2f,\"pitch\":%.2f,\"hp\":%.2f,\"max_hp\":%.2f,\"seq\":%d}\n",
                        escapeJson(activeSessionId), activeEpoch, escapeJson(worldId), escapeJson(eid), escapeJson(etype),
                        ex, ey, ez, yaw, pitch, hp, maxHp, entitySeq
                    );
                    writeLine(ch, msg);
                }
            }
            for (String oldId : new java.util.ArrayList<>(tracked.keySet())) {
                if (!current.containsKey(oldId)) {
                    entitySeq++;
                    String msg = String.format(java.util.Locale.ROOT,
                        "{\"type\":\"monster_remove\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"entity_id\":\"%s\",\"seq\":%d}\n",
                        escapeJson(activeSessionId), activeEpoch, escapeJson(oldId), entitySeq
                    );
                    writeLine(ch, msg);
                }
            }
            tracked.clear();
            tracked.putAll(current);
        } catch (Throwable ignored) {
        }
        return entitySeq;
    }

    private static String resolveEntityTypeId(Object entity) {
        try {
            Object type = invokeNoArg(entity, "getType", "method_5864");
            if (type == null) return "minecraft:pig";
            // Try EntityType.getKey(type) / builtInRegistryHolder().key().location()
            Object holder = invokeNoArg(type, "builtInRegistryHolder", "method_40124");
            if (holder != null) {
                Object keyObj = invokeNoArg(holder, "key", "method_40230");
                if (keyObj instanceof java.util.Optional<?> opt && opt.isPresent()) {
                    keyObj = opt.get();
                }
                if (keyObj != null) {
                    Object loc = invokeNoArg(keyObj, "location", "method_29177");
                    if (loc != null) return loc.toString();
                }
            }
            String desc = String.valueOf(invokeNoArg(type, "getDescriptionId", "method_5882"));
            if (desc.startsWith("entity.")) {
                String[] parts = desc.split("\\.");
                if (parts.length >= 3) return parts[1] + ":" + parts[2];
            }
        } catch (Throwable ignored) {
        }
        return "minecraft:pig";
    }

    private static String extractWorldId(Object mc, Object level) {
        String dim = "minecraft:overworld";
        try {
            Object dimKey = invokeNoArg(level, "dimension", "method_27983");
            if (dimKey != null) {
                Object loc = invokeNoArg(dimKey, "location", "method_29177");
                if (loc != null) dim = loc.toString();
            }
        } catch (Throwable ignored) {
        }
        try {
            Object srv = mc != null ? invokeNoArg(mc, "getSingleplayerServer", "method_1576") : null;
            if (srv != null) {
                Object overworld = invokeNoArg(srv, "overworld", "method_30002");
                if (overworld != null) {
                    Object seedObj = invokeNoArg(overworld, "getSeed", "method_8412");
                    if (seedObj instanceof Number num) {
                        return dim + "@seed:" + num.longValue();
                    }
                }
            }
        } catch (Throwable ignored) {
        }
        return dim;
    }

    private static void applyNeoForgePlayerMirrorAndAck(
        SocketChannel ch,
        long seq,
        String worldId,
        double x,
        double y,
        double z,
        float yaw,
        float pitch,
        boolean alive
    ) {
        // Always overwrite latest state so world-loading stalls never backlog stale frames
        latestPlayerWorldId = worldId;
        latestPlayerX = x;
        latestPlayerY = y;
        latestPlayerZ = z;
        latestPlayerYaw = yaw;
        latestPlayerPitch = pitch;
        latestPlayerAlive = alive;
        latestPlayerSeq = seq;
        if (!playerApplyScheduled.compareAndSet(false, true)) {
            return;
        }
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) {
                playerApplyScheduled.set(false);
                return;
            }
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) {
                playerApplyScheduled.set(false);
                return;
            }
            var execMethod = mc.getClass().getMethod("execute", Runnable.class);
            execMethod.invoke(mc, (Runnable) () -> {
                try {
                    String wid = latestPlayerWorldId;
                    double tx = latestPlayerX;
                    double ty = latestPlayerY;
                    double tz = latestPlayerZ;
                    float tyaw = latestPlayerYaw;
                    float tpitch = latestPlayerPitch;
                    boolean talive = latestPlayerAlive;
                    long tseq = latestPlayerSeq;

                    Object player = getFieldValue(mc, "player", "field_1724");
                    Object level = getFieldValue(mc, "level", "field_1687");
                    if (player == null || level == null) {
                        neoforgeInWorld = false;
                        return;
                    }
                    neoforgeInWorld = true;
                    String localWorld = extractWorldId(mc, level);
                    boolean applied = false;
                    String remoteDim = wid.contains("@") ? wid.substring(0, wid.indexOf('@')) : wid;
                    String localDim = localWorld.contains("@") ? localWorld.substring(0, localWorld.indexOf('@')) : localWorld;
                    if (talive && (remoteDim.isEmpty() || remoteDim.equals(localDim))) {
                        // 1. Update NeoForge IntegratedServer's ServerPlayer so anti-cheat / server ticks never rubberband back to spawn!
                        syncNeoForgeIntegratedServerPlayer(mc, tx, ty, tz, tyaw, tpitch);

                        // 2. Update client LocalPlayer + old interpolation fields (xo, yo, zo, yRotO, xRotO)
                        double cx = toDouble(invokeNoArg(player, "getX", "method_23317"));
                        double cy = toDouble(invokeNoArg(player, "getY", "method_23318"));
                        double cz = toDouble(invokeNoArg(player, "getZ", "method_23321"));
                        double distSq = (tx - cx) * (tx - cx) + (ty - cy) * (ty - cy) + (tz - cz) * (tz - cz);
                        double nx = distSq > 16.0 ? tx : cx + (tx - cx) * 0.75;
                        double ny = distSq > 16.0 ? ty : cy + (ty - cy) * 0.75;
                        double nz = distSq > 16.0 ? tz : cz + (tz - cz) * 0.75;

                        Object abilities = invokeNoArg(player, "getAbilities", "method_31549");
                        if (abilities != null) {
                            setBooleanField(abilities, "flying", "field_7479", true);
                            setBooleanField(abilities, "mayfly", "field_7478", true);
                        }
                        invokeMethod(player, "setNoGravity", new Class<?>[]{boolean.class}, new Object[]{true});
                        if (invokeMethod(player, "moveTo", new Class<?>[]{double.class, double.class, double.class, float.class, float.class}, new Object[]{nx, ny, nz, tyaw, tpitch}) == null) {
                            invokeMethod(player, "setPos", new Class<?>[]{double.class, double.class, double.class}, new Object[]{nx, ny, nz});
                            invokeMethod(player, "setYRot", new Class<?>[]{float.class}, new Object[]{tyaw});
                            invokeMethod(player, "setXRot", new Class<?>[]{float.class}, new Object[]{tpitch});
                        }
                        invokeMethod(player, "setYHeadRot", new Class<?>[]{float.class}, new Object[]{tyaw});
                        invokeMethod(player, "setYBodyRot", new Class<?>[]{float.class}, new Object[]{tyaw});
                        invokeMethod(player, "setDeltaMovement", new Class<?>[]{double.class, double.class, double.class}, new Object[]{0.0, 0.0, 0.0});
                        setDoubleField(player, "xo", "field_6014", nx);
                        setDoubleField(player, "yo", "field_6036", ny);
                        setDoubleField(player, "zo", "field_5969", nz);
                        setDoubleField(player, "xOld", "field_6038", nx);
                        setDoubleField(player, "yOld", "field_5971", ny);
                        setDoubleField(player, "zOld", "field_5989", nz);
                        setFloatField(player, "yRotO", "field_5982", tyaw);
                        setFloatField(player, "xRotO", "field_6004", tpitch);
                        setDoubleField(player, "xLast", "field_3926", nx);
                        setDoubleField(player, "yLast1", "field_3940", ny);
                        setDoubleField(player, "zLast", "field_3924", nz);
                        setFloatField(player, "yRotLast", "field_3941", tyaw);
                        setFloatField(player, "xRotLast", "field_3925", tpitch);
                        applied = true;
                        long diag = ++mirrorDiagCount;
                        if (diag == 1 || diag % 60 == 0) {
                            System.err.printf(
                                java.util.Locale.ROOT,
                                "[CombinerBusAgent][NeoForgeMirror] Applied player_sync seq=%d pos=(%.2f, %.2f, %.2f) yaw=%.1f pitch=%.1f localWorld=%s remoteWorld=%s%n",
                                tseq, nx, ny, nz, tyaw, tpitch, localWorld, wid
                            );
                        }
                    } else if (!talive && (remoteDim.isEmpty() || remoteDim.equals(localDim))) {
                        applied = true;
                    }
                    if (applied) {
                        String ack = String.format(
                            "{\"type\":\"player_sync_ack\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"seq\":%d,\"world_id\":\"%s\",\"neoforge_world_id\":\"%s\",\"applied\":true}\n",
                            escapeJson(activeSessionId),
                            activeEpoch,
                            tseq,
                            escapeJson(wid),
                            escapeJson(localWorld)
                        );
                        writeLine(ch, ack);
                    }
                } catch (Throwable t) {
                    System.err.println("[CombinerBusAgent][NeoForgeMirror] applyPlayer error: " + t);
                } finally {
                    playerApplyScheduled.set(false);
                }
            });
        } catch (Throwable t) {
            playerApplyScheduled.set(false);
            System.err.println("[CombinerBusAgent][NeoForgeMirror] schedulePlayer error: " + t);
        }
    }

    private static void syncNeoForgeIntegratedServerPlayer(Object mc, double x, double y, double z, float yaw, float pitch) {
        try {
            Object server = invokeNoArg(mc, "getSingleplayerServer", "method_1576");
            if (server == null) return;
            var execMethod = server.getClass().getMethod("execute", Runnable.class);
            execMethod.invoke(server, (Runnable) () -> {
                try {
                    Object playerList = invokeNoArg(server, "getPlayerList", "method_3760");
                    if (playerList == null) return;
                    Object playersObj = invokeNoArg(playerList, "getPlayers", "method_14571");
                    if (!(playersObj instanceof java.util.List<?> players) || players.isEmpty()) return;
                    Object sp = players.get(0);
                    if (sp == null) return;
                    Object abilities = invokeNoArg(sp, "getAbilities", "method_31549");
                    if (abilities != null) {
                        setBooleanField(abilities, "flying", "field_7479", true);
                        setBooleanField(abilities, "mayfly", "field_7478", true);
                        setBooleanField(abilities, "invulnerable", "field_7480", true);
                    }
                    invokeMethod(sp, "setNoGravity", new Class<?>[]{boolean.class}, new Object[]{true});
                    invokeMethod(sp, "setDeltaMovement", new Class<?>[]{double.class, double.class, double.class}, new Object[]{0.0, 0.0, 0.0});
                    Object conn = getFieldValue(sp, "connection", "field_13987");
                    if (conn != null) {
                        invokeMethod(
                            conn,
                            "teleport",
                            new Class<?>[]{double.class, double.class, double.class, float.class, float.class},
                            new Object[]{x, y, z, yaw, pitch}
                        );
                    } else {
                        invokeMethod(
                            sp,
                            "moveTo",
                            new Class<?>[]{double.class, double.class, double.class, float.class, float.class},
                            new Object[]{x, y, z, yaw, pitch}
                        );
                    }
                } catch (Throwable ignored) {
                }
            });
        } catch (Throwable ignored) {
        }
    }

    private static void upsertNeoForgeMirrorEntityAndAck(
        SocketChannel ch,
        long seq,
        String entityId,
        String entityType,
        String worldId,
        double x,
        double y,
        double z,
        float yaw,
        float pitch,
        float hp,
        Map<String, Long> entityLastSeq,
        Map<String, Integer> mirrorIds,
        int[] nextId
    ) {
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;
            var execMethod = mc.getClass().getMethod("execute", Runnable.class);
            execMethod.invoke(mc, (Runnable) () -> {
                try {
                    Object level = getFieldValue(mc, "level", "field_1687");
                    Object player = getFieldValue(mc, "player", "field_1724");
                    if (level == null || player == null) return;
                    String localWorld = extractWorldId(mc, level);
                    String remoteDim = worldId.contains("@") ? worldId.substring(0, worldId.indexOf('@')) : worldId;
                    String localDim = localWorld.contains("@") ? localWorld.substring(0, localWorld.indexOf('@')) : localWorld;
                    if (!remoteDim.isEmpty() && !remoteDim.equals(localDim)) return;

                    Integer cid = mirrorIds.get(entityId);
                    Object entity = null;
                    if (cid != null) {
                        entity = invokeMethod(level, "getEntity", new Class<?>[]{int.class}, new Object[]{cid});
                    }
                    boolean applied = false;
                    if (entity == null) {
                        Class<?> etClass = findLoadedClass("net.minecraft.world.entity.EntityType", "net.minecraft.class_1299");
                        if (etClass == null) return;
                        Object optObj = invokeStaticMethod(etClass, "byString", new Class<?>[]{String.class}, new Object[]{entityType});
                        if (!(optObj instanceof java.util.Optional<?> opt) || opt.isEmpty()) return;
                        Object et = opt.get();
                        entity = createEntityFromType(et, level);
                        if (entity == null) return;
                        int assignedId = cid != null ? cid : nextId[0]--;
                        mirrorIds.put(entityId, assignedId);
                        java.util.UUID mirrorUuid = java.util.UUID.nameUUIDFromBytes(("combiner-mirror:" + entityId).getBytes(StandardCharsets.UTF_8));
                        invokeMethod(entity, "setUUID", new Class<?>[]{java.util.UUID.class}, new Object[]{mirrorUuid});
                        invokeMethod(entity, "setId", new Class<?>[]{int.class}, new Object[]{assignedId});
                        invokeMethod(entity, "setNoGravity", new Class<?>[]{boolean.class}, new Object[]{true});
                        invokeMethod(entity, "setNoAi", new Class<?>[]{boolean.class}, new Object[]{true});
                        invokeMethod(entity, "syncPacketPositionCodec", new Class<?>[]{double.class, double.class, double.class}, new Object[]{x, y, z});
                        if (invokeMethod(entity, "moveTo", new Class<?>[]{double.class, double.class, double.class, float.class, float.class}, new Object[]{x, y, z, yaw, pitch}) == null) {
                            invokeMethod(entity, "setPos", new Class<?>[]{double.class, double.class, double.class}, new Object[]{x, y, z});
                            invokeMethod(entity, "setYRot", new Class<?>[]{float.class}, new Object[]{yaw});
                            invokeMethod(entity, "setXRot", new Class<?>[]{float.class}, new Object[]{pitch});
                        }
                        invokeMethod(entity, "setYHeadRot", new Class<?>[]{float.class}, new Object[]{yaw});
                        invokeMethod(entity, "setYBodyRot", new Class<?>[]{float.class}, new Object[]{yaw});
                        Class<?> entityBase = findLoadedClass("net.minecraft.world.entity.Entity", "net.minecraft.class_1297");
                        if (entityBase != null) {
                            invokeMethod(level, "addEntity", new Class<?>[]{entityBase}, new Object[]{entity});
                            Object check = invokeMethod(level, "getEntity", new Class<?>[]{int.class}, new Object[]{assignedId});
                            applied = (check != null);
                            if (applied && mirrorIds.size() <= 5) {
                                System.err.printf(
                                    java.util.Locale.ROOT,
                                    "[CombinerBusAgent][NeoForgeMirror] Spawned mirror entity type=%s id=%d pos=(%.1f, %.1f, %.1f)%n",
                                    entityType, assignedId, x, y, z
                                );
                            }
                        }
                    } else {
                        invokeMethod(entity, "syncPacketPositionCodec", new Class<?>[]{double.class, double.class, double.class}, new Object[]{x, y, z});
                        if (invokeMethod(entity, "lerpTo", new Class<?>[]{double.class, double.class, double.class, float.class, float.class, int.class}, new Object[]{x, y, z, yaw, pitch, 3}) == null) {
                            invokeMethod(entity, "moveTo", new Class<?>[]{double.class, double.class, double.class, float.class, float.class}, new Object[]{x, y, z, yaw, pitch});
                        }
                        invokeMethod(entity, "setYHeadRot", new Class<?>[]{float.class}, new Object[]{yaw});
                        invokeMethod(entity, "setYBodyRot", new Class<?>[]{float.class}, new Object[]{yaw});
                        invokeMethod(entity, "setDeltaMovement", new Class<?>[]{double.class, double.class, double.class}, new Object[]{0.0, 0.0, 0.0});
                        invokeMethod(entity, "setHealth", new Class<?>[]{float.class}, new Object[]{hp});
                        applied = true;
                    }
                    if (applied) {
                        synchronized (entityLastSeq) {
                            entityLastSeq.put(entityId, seq);
                        }
                        String ack = String.format(
                            "{\"type\":\"monster_ack\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"entity_id\":\"%s\",\"seq\":%d,\"applied\":true}\n",
                            escapeJson(activeSessionId),
                            activeEpoch,
                            escapeJson(entityId),
                            seq
                        );
                        writeLine(ch, ack);
                    }
                } catch (Throwable t) {
                    System.err.println("[CombinerBusAgent][NeoForgeMirror] upsertEntity error: " + t);
                }
            });
        } catch (Throwable t) {
            System.err.println("[CombinerBusAgent][NeoForgeMirror] scheduleEntity error: " + t);
        }
    }

    private static Object createEntityFromType(Object entityType, Object level) {
        Class<?> levelBase = findLoadedClass("net.minecraft.world.level.Level", "net.minecraft.class_1937");
        if (levelBase == null) return null;
        // 1.21.4: EntityType.create(Level, EntitySpawnReason)
        Class<?> reasonClass = findLoadedClass("net.minecraft.world.entity.EntitySpawnReason", "net.minecraft.class_3730");
        if (reasonClass != null && reasonClass.isEnum()) {
            Object[] constants = reasonClass.getEnumConstants();
            if (constants != null && constants.length > 0) {
                Object reason = constants[0];
                for (Object c : constants) {
                    String cn = String.valueOf(c);
                    if ("LOAD".equals(cn) || "EVENT".equals(cn) || "COMMAND".equals(cn)) {
                        reason = c;
                        if ("LOAD".equals(cn)) break;
                    }
                }
                Object created = invokeMethod(entityType, "create", new Class<?>[]{levelBase, reasonClass}, new Object[]{level, reason});
                if (created != null) return created;
            }
        }
        return invokeMethod(entityType, "create", new Class<?>[]{levelBase}, new Object[]{level});
    }

    private static void removeNeoForgeMirrorEntityAndAck(
        SocketChannel ch,
        long seq,
        String entityId,
        Map<String, Integer> mirrorIds
    ) {
        Integer cid = mirrorIds.remove(entityId);
        if (cid == null) return;
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;
            var execMethod = mc.getClass().getMethod("execute", Runnable.class);
            execMethod.invoke(mc, (Runnable) () -> {
                try {
                    Object level = getFieldValue(mc, "level", "field_1687");
                    if (level == null) return;
                    Class<?> rrClass = findLoadedClass("net.minecraft.world.entity.Entity$RemovalReason", "net.minecraft.class_1297$class_5529");
                    if (rrClass != null && rrClass.isEnum()) {
                        Object[] constants = rrClass.getEnumConstants();
                        if (constants != null && constants.length > 0) {
                            Object reason = constants[0];
                            for (Object c : constants) {
                                if ("DISCARDED".equals(String.valueOf(c))) {
                                    reason = c;
                                    break;
                                }
                            }
                            invokeMethod(level, "removeEntity", new Class<?>[]{int.class, rrClass}, new Object[]{cid, reason});
                            String ack = String.format(
                                "{\"type\":\"monster_ack\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"entity_id\":\"%s\",\"seq\":%d,\"applied\":true}\n",
                                escapeJson(activeSessionId),
                                activeEpoch,
                                escapeJson(entityId),
                                seq
                            );
                            writeLine(ch, ack);
                        }
                    }
                } catch (Throwable ignored) {
                }
            });
        } catch (Throwable ignored) {
        }
    }

    private static void clearNeoForgeMirrorEntities(Map<String, Integer> mirrorIds) {
        for (String eid : new java.util.ArrayList<>(mirrorIds.keySet())) {
            Integer cid = mirrorIds.remove(eid);
            if (cid != null) {
                removeNeoForgeMirrorEntityById(cid);
            }
        }
    }

    private static void removeNeoForgeMirrorEntityById(int cid) {
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;
            var execMethod = mc.getClass().getMethod("execute", Runnable.class);
            execMethod.invoke(mc, (Runnable) () -> {
                try {
                    Object level = getFieldValue(mc, "level", "field_1687");
                    if (level == null) return;
                    Class<?> rrClass = findLoadedClass("net.minecraft.world.entity.Entity$RemovalReason", "net.minecraft.class_1297$class_5529");
                    if (rrClass != null && rrClass.isEnum()) {
                        Object[] constants = rrClass.getEnumConstants();
                        if (constants != null && constants.length > 0) {
                            Object reason = constants[0];
                            for (Object c : constants) {
                                if ("DISCARDED".equals(String.valueOf(c))) {
                                    reason = c;
                                    break;
                                }
                            }
                            invokeMethod(level, "removeEntity", new Class<?>[]{int.class, rrClass}, new Object[]{cid, reason});
                        }
                    }
                } catch (Throwable ignored) {
                }
            });
        } catch (Throwable ignored) {
        }
    }

    private static Object invokeMethod(Object target, String name, Class<?>[] paramTypes, Object[] args) {
        try {
            var m = target.getClass().getMethod(name, paramTypes);
            m.setAccessible(true);
            return m.invoke(target, args);
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static Object invokeStaticMethod(Class<?> cls, String name, Class<?>[] paramTypes, Object[] args) {
        try {
            var m = cls.getMethod(name, paramTypes);
            m.setAccessible(true);
            return m.invoke(null, args);
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static double extractJsonDouble(String json, String key, double fallback) {
        String pat = "\"" + key + "\":";
        int idx = json.indexOf(pat);
        if (idx < 0) return fallback;
        int start = idx + pat.length();
        int end = start;
        while (end < json.length() && (Character.isDigit(json.charAt(end)) || json.charAt(end) == '-' || json.charAt(end) == '.')) {
            end++;
        }
        if (end == start) return fallback;
        try {
            return Double.parseDouble(json.substring(start, end));
        } catch (NumberFormatException e) {
            return fallback;
        }
    }

    private static Class<?> findLoadedClass(String primary, String intermediary) {
        Class<?> cached = CLASS_CACHE.get(primary);
        if (cached != null) return cached;
        Instrumentation inst = savedInst;
        if (inst == null) return null;
        for (Class<?> c : inst.getAllLoadedClasses()) {
            String n = c.getName();
            if (primary.equals(n) || intermediary.equals(n)) {
                CLASS_CACHE.put(primary, c);
                return c;
            }
        }
        return null;
    }

    private static Object invokeStaticNoArg(Class<?> cls, String m1, String m2) {
        for (String name : new String[]{m1, m2}) {
            try {
                var m = cls.getMethod(name);
                m.setAccessible(true);
                return m.invoke(null);
            } catch (Throwable ignored) {}
        }
        return null;
    }

    private static Object invokeNoArg(Object target, String m1, String m2) {
        for (String name : new String[]{m1, m2}) {
            try {
                var m = target.getClass().getMethod(name);
                m.setAccessible(true);
                return m.invoke(target);
            } catch (Throwable ignored) {}
        }
        return null;
    }

    private static Object getFieldValue(Object target, String f1, String f2) {
        for (String name : new String[]{f1, f2}) {
            Class<?> c = target.getClass();
            while (c != null) {
                try {
                    var f = c.getDeclaredField(name);
                    f.setAccessible(true);
                    return f.get(target);
                } catch (Throwable ignored) {}
                c = c.getSuperclass();
            }
        }
        return null;
    }

    private static void setDoubleField(Object target, String f1, String f2, double val) {
        for (String name : new String[]{f1, f2}) {
            Class<?> c = target.getClass();
            while (c != null) {
                try {
                    var f = c.getDeclaredField(name);
                    f.setAccessible(true);
                    f.setDouble(target, val);
                    return;
                } catch (Throwable ignored) {}
                c = c.getSuperclass();
            }
        }
    }

    private static void setFloatField(Object target, String f1, String f2, float val) {
        for (String name : new String[]{f1, f2}) {
            Class<?> c = target.getClass();
            while (c != null) {
                try {
                    var f = c.getDeclaredField(name);
                    f.setAccessible(true);
                    f.setFloat(target, val);
                    return;
                } catch (Throwable ignored) {}
                c = c.getSuperclass();
            }
        }
    }

    private static void setBooleanField(Object target, String f1, String f2, boolean val) {
        for (String name : new String[]{f1, f2}) {
            Class<?> c = target.getClass();
            while (c != null) {
                try {
                    var f = c.getDeclaredField(name);
                    f.setAccessible(true);
                    f.setBoolean(target, val);
                    return;
                } catch (Throwable ignored) {}
                c = c.getSuperclass();
            }
        }
    }

    private static double toDouble(Object v) {
        return v instanceof Number ? ((Number) v).doubleValue() : 0.0;
    }

    private static float toFloat(Object v) {
        return v instanceof Number ? ((Number) v).floatValue() : 0.0f;
    }

    private static long extractJsonLong(String json, String key, long fallback) {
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

    private static String extractJsonString(String json, String key) {
        String pat = "\"" + key + "\":\"";
        int idx = json.indexOf(pat);
        if (idx < 0) return "";
        int start = idx + pat.length();
        int end = json.indexOf('"', start);
        if (end < 0) return "";
        return json.substring(start, end);
    }
}
