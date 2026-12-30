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
    private static volatile boolean neoforgeInitialPoseSynced = false;
    private static volatile boolean registrySynced = false;
    private static volatile String lastItemSyncKey = "";
    private static volatile String lastBlockSyncKey = "";
    private static final java.util.concurrent.atomic.AtomicLong itemBlockSeq = new java.util.concurrent.atomic.AtomicLong(0L);
    private static final java.util.concurrent.atomic.AtomicBoolean fabricItemBlockSampling = new java.util.concurrent.atomic.AtomicBoolean(false);
    private static final java.util.Map<String, String> fabricBlockCache = new java.util.concurrent.ConcurrentHashMap<>();
    private static final java.util.Map<String, Object> fabricBlockStateCache = new java.util.concurrent.ConcurrentHashMap<>();
    private static final int PENDING_BLOCK_SYNC_MAX = 1024;
    private static final java.util.LinkedHashMap<String, String[]> pendingNeoForgeBlockSyncs = new java.util.LinkedHashMap<>(128, 0.75f, true);
    private static volatile String latestMirrorMainItem = "";
    private static volatile int latestMirrorMainCount = 0;
    private static volatile String latestMirrorOffItem = "";
    private static volatile int latestMirrorOffCount = 0;
    private static volatile int latestMirrorSlot = 0;
    private static volatile long latestMirrorItemSeq = 0;
    private static volatile long appliedMirrorItemSeq = 0;
    private static volatile float latestMirrorHp = -1.0f;
    private static volatile int latestMirrorFood = -1;
    private static volatile int latestMirrorXpLevel = -1;
    private static volatile float latestMirrorXpProg = -1.0f;
    private static volatile int latestMirrorXpTotal = -1;
    private static volatile long latestMirrorDayTime = -1L;
    private static volatile String latestMirrorHotbar = "";
    private static volatile boolean createProbeReported = false;
    private static volatile Boolean createProbeLast = null;
    private static final java.util.concurrent.atomic.AtomicLong mechanicalSeq =
        new java.util.concurrent.atomic.AtomicLong(0L);
    private static final java.util.concurrent.atomic.AtomicBoolean fabricEntitySampling =
        new java.util.concurrent.atomic.AtomicBoolean(false);
    private static final java.util.concurrent.atomic.AtomicBoolean fabricMechSampling =
        new java.util.concurrent.atomic.AtomicBoolean(false);
    private static volatile long neoforgeRecvPlayerCount = 0L;
    private static volatile ClassLoader gameClassLoader = null;

    static ClassLoader getGameClassLoader() {
        return gameClassLoader;
    }
    private static final java.util.Set<ClassLoader> CANDIDATE_CLASSLOADERS = java.util.Collections.newSetFromMap(new java.util.concurrent.ConcurrentHashMap<>());
    private static final java.io.PrintStream RAW_ERR = new java.io.PrintStream(
        new java.io.FileOutputStream(java.io.FileDescriptor.err),
        true,
        StandardCharsets.UTF_8
    );

    static void agentLog(String msg) {
        RAW_ERR.println(msg);
    }

    private static final java.util.Set<String> loggedModuleAccessFailures =
        java.util.concurrent.ConcurrentHashMap.newKeySet();
    private static final java.util.concurrent.atomic.AtomicLong blockMirrorErrorCount =
        new java.util.concurrent.atomic.AtomicLong(0L);
    private static final java.util.concurrent.atomic.AtomicLong fabricPlayerSeq =
        new java.util.concurrent.atomic.AtomicLong(0L);
    private static final java.util.concurrent.atomic.AtomicLong fabricEntitySeq =
        new java.util.concurrent.atomic.AtomicLong(0L);
    private static volatile boolean fabricInWorldFlag = false;
    private static volatile boolean latestMirrorCreatePresent = false;
    private static volatile String latestMirrorMechSummary = "";
    private static final java.util.concurrent.atomic.AtomicLong neoforgeMechRecvCount =
        new java.util.concurrent.atomic.AtomicLong(0L);

    static void ensureModuleAccess(Class<?> targetClass) {
        if (targetClass == null) return;
        Instrumentation inst = savedInst;
        if (inst == null) return;
        String pkg = null;
        Module mod = null;
        try {
            mod = targetClass.getModule();
            if (mod == null || !mod.isNamed()) return;
            pkg = targetClass.getPackageName();
            if (pkg == null || pkg.isEmpty()) return;
            Module agentMod = CombinerBusAgent.class.getModule();
            if (mod.isOpen(pkg, agentMod)) return;
            java.util.Set<Module> targets = java.util.Set.of(agentMod);
            inst.redefineModule(
                mod,
                java.util.Collections.emptySet(),
                java.util.Map.of(pkg, targets),
                java.util.Map.of(pkg, targets),
                java.util.Collections.emptySet(),
                java.util.Collections.emptyMap()
            );
        } catch (Throwable t) {
            String key = (mod != null ? mod.getName() : "?") + "/" + (pkg != null ? pkg : "?");
            if (loggedModuleAccessFailures.add(key)) {
                agentLog("[CombinerBusAgent][JPMS] ensureModuleAccess failed for " + key + ": " + t);
            }
        }
    }

    private static java.lang.reflect.Method findAccessibleMethod(Class<?> startClass, String name, Class<?>... paramTypes) throws NoSuchMethodException {
        // 1. Check implemented interfaces (e.g. java.util.concurrent.Executor.execute from java.base!)
        Class<?> cur = startClass;
        while (cur != null) {
            for (Class<?> iface : cur.getInterfaces()) {
                try {
                    ensureModuleAccess(iface);
                    java.lang.reflect.Method im = iface.getMethod(name, paramTypes);
                    im.setAccessible(true);
                    return im;
                } catch (Throwable ignored) {
                }
            }
            cur = cur.getSuperclass();
        }
        // 2. Walk class hierarchy with module access opened
        cur = startClass;
        while (cur != null) {
            ensureModuleAccess(cur);
            try {
                java.lang.reflect.Method dm = cur.getDeclaredMethod(name, paramTypes);
                dm.setAccessible(true);
                return dm;
            } catch (NoSuchMethodException ignored) {
            }
            cur = cur.getSuperclass();
        }
        ensureModuleAccess(startClass);
        java.lang.reflect.Method m = startClass.getMethod(name, paramTypes);
        m.setAccessible(true);
        return m;
    }

    public static void premain(String agentArgs, Instrumentation inst) {
        savedInst = inst;
        if (inst != null) {
            inst.addTransformer(new java.lang.instrument.ClassFileTransformer() {
                @Override
                public byte[] transform(
                    ClassLoader loader,
                    String className,
                    Class<?> classBeingRedefined,
                    java.security.ProtectionDomain protectionDomain,
                    byte[] classfileBuffer
                ) {
                    if (loader != null && className != null) {
                        if (className.startsWith("net/minecraft/")) {
                            gameClassLoader = loader;
                            CANDIDATE_CLASSLOADERS.add(loader);
                        } else if (className.startsWith("net/neoforged/") || className.startsWith("cpw/mods/")) {
                            CANDIDATE_CLASSLOADERS.add(loader);
                        }
                    }
                    return null;
                }
            }, false);
        }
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

    static String escapeJson(String s) {
        if (s == null) return "";
        return s.replace("\\", "\\\\")
            .replace("\"", "\\\"")
            .replace("\n", "\\n")
            .replace("\r", "\\r")
            .replace("\t", "\\t");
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
                    java.nio.ByteBuffer handshakeBuf = java.nio.ByteBuffer.allocate(4096);
                    StringBuilder handshakeSb = new StringBuilder();
                    String line = null;
                    while (true) {
                        handshakeBuf.clear();
                        int hn = ch.read(handshakeBuf);
                        if (hn < 0) break;
                        if (hn > 0) {
                            handshakeBuf.flip();
                            handshakeSb.append(StandardCharsets.UTF_8.decode(handshakeBuf));
                            int hnl = handshakeSb.indexOf("\n");
                            if (hnl >= 0) {
                                line = handshakeSb.substring(0, hnl).trim();
                                handshakeSb.delete(0, hnl + 1);
                                if (line.contains("agent_hello_ack")) {
                                    break;
                                }
                            }
                        }
                    }
                    if (line != null && line.contains("agent_hello_ack")) {
                        agentLog("[CombinerBusAgent][" + activeLoader + "] Connected to DataBus (session=" + activeSessionId + " epoch=" + activeEpoch + ")");
                        ch.configureBlocking(false);
                        long lastPlayerSeq = 0L;
                        long tickCount = 0L;
                        boolean fabricInWorld = false;
                        Map<String, String> fabricTrackedEntities = new java.util.concurrent.ConcurrentHashMap<>();
                        Map<String, Long> neoforgeEntityLastSeq = new java.util.concurrent.ConcurrentHashMap<>();
                        Map<String, Integer> neoforgeMirrorEntityIds = new java.util.concurrent.ConcurrentHashMap<>();
                        int[] nextMirrorEntityId = new int[]{-1000001};
                        StringBuilder readBuf = new StringBuilder(handshakeSb);
                        ByteBuffer inBuf = ByteBuffer.allocate(65536);
                        java.nio.charset.CharsetDecoder utf8Dec = StandardCharsets.UTF_8.newDecoder()
                            .onMalformedInput(java.nio.charset.CodingErrorAction.REPLACE)
                            .onUnmappableCharacter(java.nio.charset.CodingErrorAction.REPLACE);
                        java.nio.CharBuffer charBuf = java.nio.CharBuffer.allocate(65536);
                        try {
                        while (ch.isOpen()) {
                            boolean eof = false;
                            while (true) {
                                int n = ch.read(inBuf);
                                if (n < 0) {
                                    eof = true;
                                    break;
                                }
                                if (n == 0) {
                                    break;
                                }
                                inBuf.flip();
                                charBuf.clear();
                                utf8Dec.decode(inBuf, charBuf, false);
                                charBuf.flip();
                                readBuf.append(charBuf);
                                inBuf.compact();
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
                                            agentLog("[CombinerBusAgent][NeoForgeMirror] inbound error: " + t);
                                        }
                                    } else if ("fabric".equals(activeLoader)) {
                                        try {
                                            handleNeoForgeInbound(
                                                ch,
                                                inbound,
                                                lastPlayerSeq,
                                                neoforgeEntityLastSeq,
                                                neoforgeMirrorEntityIds,
                                                nextMirrorEntityId
                                            );
                                        } catch (Throwable t) {
                                            agentLog("[CombinerBusAgent][Fabric] inbound error: " + t);
                                        }
                                    }
                                }
                            }
                        if (eof) {
                            agentLog("[CombinerBusAgent] DataBus EOF for loader=" + activeLoader + ", reconnecting...");
                            break;
                        }
                        if ("neoforge".equals(activeLoader)) {
                            if (!neoforgeInWorld && latestPlayerSeq > 0 && tickCount % 4 == 0) {
                                applyNeoForgePlayerMirrorAndAck(
                                    ch,
                                    latestPlayerSeq,
                                    latestPlayerWorldId,
                                    latestPlayerX,
                                    latestPlayerY,
                                    latestPlayerZ,
                                    latestPlayerYaw,
                                    latestPlayerPitch,
                                    latestPlayerAlive
                                );
                            }
                            if (tickCount % 40 == 0) {
                                writeLine(ch, "\n");
                                agentLog("[CombinerBusAgent][NeoForge] Heartbeat tick=" + tickCount + " recvPlayer=" + neoforgeRecvPlayerCount + " inWorld=" + neoforgeInWorld + " gameCL=" + (gameClassLoader != null ? gameClassLoader.getClass().getName() : "null"));
                            }
                        }
                        if (!registrySynced && (fabricInWorld || neoforgeInWorld) && tickCount % 20 == 0) {
                            String regMsg = sampleRegistrySync();
                            if (regMsg != null) {
                                registrySynced = true;
                                writeLine(ch, regMsg);
                                agentLog("[CombinerBusAgent] Sent registry_sync for loader=" + activeLoader);
                            }
                        }
                        if ("neoforge".equals(activeLoader) && neoforgeInWorld) {
                            flushPendingNeoForgeBlockSyncs();
                            if (tickCount % 4 == 0) {
                                ModBlockProxyHelper.sampleNeoForgeModBlocks(ch, activeSessionId, activeEpoch);
                            }
                            if (tickCount % 20 == 0) {
                                sampleAndSendFabricCreateMechanical(ch);
                                CraftRegistryBridge.sampleNeoForgeRegistrySync(ch, activeSessionId, activeEpoch);
                            }
                            if (latestMirrorItemSeq > appliedMirrorItemSeq || (tickCount % 20 == 0 && latestMirrorItemSeq > 0)) {
                                appliedMirrorItemSeq = latestMirrorItemSeq;
                                applyNeoForgeMirrorItems(
                                    latestMirrorMainItem,
                                    latestMirrorMainCount,
                                    latestMirrorOffItem,
                                    latestMirrorOffCount,
                                    latestMirrorSlot
                                );
                            }
                        }
                        if ("fabric".equals(activeLoader)) {
                            long nextPlayerSeq = fabricPlayerSeq.incrementAndGet();
                            String syncMsg = sampleFabricPlayerSync(nextPlayerSeq);
                            if (syncMsg != null) {
                                fabricInWorld = true;
                                fabricInWorldFlag = true;
                                writeLine(ch, syncMsg);
                                BlockEventSyncBridge.sampleHotspotBlock(
                                    ch, activeSessionId, activeEpoch, fabricBlockStateCache, fabricBlockCache, itemBlockSeq::incrementAndGet
                                );
                                CraftRegistryBridge.sampleFabricScreenState(ch, activeSessionId, activeEpoch);
                                if (tickCount % 4 == 0) {
                                    boolean forceRefresh = (tickCount % 60 == 0);
                                    sampleAndSendFabricEntities(ch, fabricTrackedEntities, forceRefresh);
                                }
                                if (tickCount % 4 == 0) {
                                    sampleAndSendFabricItemAndBlock(ch);
                                }
                                if (tickCount % 10 == 0) {
                                    ContainerSyncBridge.sampleFabricContainerSync(ch, activeSessionId, activeEpoch);
                                    CombatDropSyncBridge.sampleFabricDrops(ch, activeSessionId, activeEpoch);
                                }
                                if (tickCount % 20 == 0) {
                                    sampleAndSendFabricCreateMechanical(ch);
                                }
                            } else {
                                fabricPlayerSeq.decrementAndGet();
                                if (fabricInWorld) {
                                    fabricInWorld = false;
                                    fabricInWorldFlag = false;
                                    fabricTrackedEntities.clear();
                                    fabricBlockCache.clear();
                                    fabricBlockStateCache.clear();
                                    BlockEventSyncBridge.reset();
                                    lastItemSyncKey = "";
                                    lastBlockSyncKey = "";
                                    ContainerSyncBridge.reset();
                                    CombatDropSyncBridge.reset();
                                    CraftRegistryBridge.reset();
                                    ModBlockProxyHelper.reset();
                                    WorldBlockReconcileHelper.reset("fabric_player_leave");
                                    long leaveSeq = fabricPlayerSeq.incrementAndGet();
                                    String leaveMsg = String.format(
                                        "{\"type\":\"player_leave\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"seq\":%d}\n",
                                        escapeJson(activeSessionId),
                                        activeEpoch,
                                        leaveSeq
                                    );
                                    writeLine(ch, leaveMsg);
                                    agentLog("[CombinerBusAgent][Fabric] Sent player_leave seq=" + leaveSeq);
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
                        } finally {
                            fabricInWorldFlag = false;
                            registrySynced = false;
                            createProbeReported = false;
                            createProbeLast = null;
                            if ("neoforge".equals(activeLoader)) {
                                neoforgeInWorld = false;
                                neoforgeInitialPoseSynced = false;
                                latestPlayerSeq = 0L;
                                appliedMirrorItemSeq = 0L;
                                latestMirrorItemSeq = 0L;
                                latestMirrorMainItem = "";
                                latestMirrorMainCount = 0;
                                latestMirrorOffItem = "";
                                latestMirrorOffCount = 0;
                                latestMirrorSlot = 0;
                                latestMirrorHotbar = "";
                                latestMirrorCreatePresent = false;
                                latestMirrorMechSummary = "";
                                synchronized (pendingNeoForgeBlockSyncs) {
                                    pendingNeoForgeBlockSyncs.clear();
                                }
                                clearNeoForgeMirrorEntities(neoforgeMirrorEntityIds);
                            }
                            WorldBlockReconcileHelper.reset("fabric_disconnect");
                            fabricBlockCache.clear();
                            fabricBlockStateCache.clear();
                            BlockEventSyncBridge.reset();
                            lastItemSyncKey = "";
                            lastBlockSyncKey = "";
                            ContainerSyncBridge.reset();
                            CombatDropSyncBridge.reset();
                            CraftRegistryBridge.reset();
                            ModBlockProxyHelper.reset();
                        }
                    }
            } catch (IOException e) {
                agentLog("[CombinerBusAgent][" + activeLoader + "] IOException in loop: " + e);
            } catch (Throwable t) {
                agentLog("[CombinerBusAgent][" + activeLoader + "] Loop error: " + t);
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

    static void writeLine(SocketChannel ch, String line) throws IOException {
        synchronized (ch) {
            ByteBuffer buf = ByteBuffer.wrap(line.getBytes(StandardCharsets.UTF_8));
            long deadline = System.currentTimeMillis() + 500L;
            while (buf.hasRemaining()) {
                int w = ch.write(buf);
                if (w == 0) {
                    if (System.currentTimeMillis() >= deadline) {
                        throw new IOException("DataBus write backpressure timeout");
                    }
                    try {
                        Thread.sleep(1L);
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        throw new IOException("Interrupted during DataBus write", e);
                    }
                }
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
        boolean isInteractIntent = inbound.contains("\"type\":\"interact_intent\"") && "fabric".equals(activeLoader);
        boolean isInteractAck = inbound.contains("\"type\":\"interact_ack\"") && "neoforge".equals(activeLoader);
        boolean isDropPickupIntent = inbound.contains("\"type\":\"drop_pickup_intent\"") && "fabric".equals(activeLoader);
        boolean isDropPickupAck = inbound.contains("\"type\":\"drop_pickup_ack\"") && "neoforge".equals(activeLoader);
        boolean isModBlockProxy = inbound.contains("\"type\":\"mod_block_proxy\"") && "fabric".equals(activeLoader);
        if (isDropPickupAck) {
            long ackEpoch = extractJsonLong(inbound, "authority_epoch", -1L);
            String ackSess = extractJsonString(inbound, "session_id");
            if (!ackSess.isEmpty() && !activeSessionId.equals(ackSess)) return lastPlayerSeq;
            if (ackEpoch >= 0 && ackEpoch < activeEpoch) return lastPlayerSeq;
            CombatDropSyncBridge.handleNeoForgeInbound(ch, inbound, activeSessionId, activeEpoch);
            return lastPlayerSeq;
        }
        if (isInteractAck) {
            long ackEpoch = extractJsonLong(inbound, "authority_epoch", -1L);
            String ackSess = extractJsonString(inbound, "session_id");
            if (!ackSess.isEmpty() && !activeSessionId.equals(ackSess)) return lastPlayerSeq;
            if (ackEpoch >= 0 && ackEpoch < activeEpoch) return lastPlayerSeq;
            String reqId = extractJsonString(inbound, "request_id");
            String targetId = extractJsonString(inbound, "target_id");
            boolean accepted = inbound.contains("\"accepted\":true");
            String reason = extractJsonString(inbound, "reason");
            agentLog(
                "[CombinerBusAgent][NeoForge] Recv interact_ack req=" + reqId
                + " target=" + targetId
                + " accepted=" + accepted
                + " reason=" + reason
            );
            return lastPlayerSeq;
        }
        if (!isInteractIntent && !isDropPickupIntent && !isModBlockProxy && !inbound.contains("\"loader\":\"fabric\"")) return lastPlayerSeq;
        long epoch = extractJsonLong(inbound, "authority_epoch", -1L);
        String sess = extractJsonString(inbound, "session_id");
        if (!activeSessionId.equals(sess)) return lastPlayerSeq;
        if (epoch < activeEpoch) return lastPlayerSeq;
        if (epoch > activeEpoch && "neoforge".equals(activeLoader)) {
            agentLog("[CombinerBusAgent][NeoForgeMirror] Advancing activeEpoch " + activeEpoch + " -> " + epoch);
            activeEpoch = epoch;
            lastPlayerSeq = 0L;
            entityLastSeq.clear();
            latestMirrorItemSeq = 0L;
            appliedMirrorItemSeq = 0L;
            latestMirrorMainItem = "";
            latestMirrorOffItem = "";
            latestMirrorHotbar = "";
            latestMirrorCreatePresent = false;
            latestMirrorMechSummary = "";
            ContainerSyncBridge.reset();
            CombatDropSyncBridge.reset();
            ModBlockProxyHelper.reset();
            neoforgeInitialPoseSynced = false;
            synchronized (pendingNeoForgeBlockSyncs) {
                pendingNeoForgeBlockSyncs.clear();
            }
            WorldBlockReconcileHelper.reset("neoforge_epoch_advance");
        }

        if (inbound.contains("\"type\":\"player_sync\"")) {
            long seq = extractJsonLong(inbound, "seq", -1L);
            if (seq <= lastPlayerSeq) return lastPlayerSeq;
            long rc = ++neoforgeRecvPlayerCount;
            if (rc == 1 || rc % 40 == 0) {
                agentLog("[CombinerBusAgent][NeoForge] Recv player_sync seq=" + seq + " count=" + rc + " inWorld=" + neoforgeInWorld);
            }
            String worldId = extractJsonString(inbound, "world_id");
            double x = extractJsonDouble(inbound, "x", 0.0);
            double y = extractJsonDouble(inbound, "y", 64.0);
            double z = extractJsonDouble(inbound, "z", 0.0);
            latestMirrorHp = (float) extractJsonDouble(inbound, "hp", -1.0);
            latestMirrorFood = (int) extractJsonLong(inbound, "food", -1);
            latestMirrorXpLevel = (int) extractJsonLong(inbound, "xp_level", -1);
            latestMirrorXpProg = (float) extractJsonDouble(inbound, "xp_prog", -1.0);
            latestMirrorXpTotal = (int) extractJsonLong(inbound, "xp_total", -1);
            latestMirrorDayTime = extractJsonLong(inbound, "day_time", -1L);
            float yaw = (float) extractJsonDouble(inbound, "yaw", 0.0);
            float pitch = (float) extractJsonDouble(inbound, "pitch", 0.0);
            boolean alive = !inbound.contains("\"alive\":false");
            applyNeoForgePlayerMirrorAndAck(ch, seq, worldId, x, y, z, yaw, pitch, alive);
            return seq;
        } else if (inbound.contains("\"type\":\"player_leave\"")) {
            clearNeoForgeMirrorEntities(mirrorEntityIds);
            entityLastSeq.clear();
            latestMirrorItemSeq = 0L;
            appliedMirrorItemSeq = 0L;
            latestMirrorMainItem = "";
            latestMirrorOffItem = "";
            latestMirrorHotbar = "";
            latestMirrorCreatePresent = false;
            latestMirrorMechSummary = "";
            ContainerSyncBridge.reset();
            CombatDropSyncBridge.reset();
            ModBlockProxyHelper.reset();
            neoforgeInitialPoseSynced = false;
            synchronized (pendingNeoForgeBlockSyncs) {
                pendingNeoForgeBlockSyncs.clear();
            }
            WorldBlockReconcileHelper.reset("neoforge_player_leave");
            agentLog("[CombinerBusAgent][NeoForgeMirror] Handled player_leave: cleared mirror entities, items & mechanical state");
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
        } else if (inbound.contains("\"type\":\"item_sync\"") && "neoforge".equals(activeLoader)) {
            long seq = extractJsonLong(inbound, "seq", 0);
            if (seq <= latestMirrorItemSeq) {
                return lastPlayerSeq;
            }
            String mainItem = extractJsonString(inbound, "mapped_main_hand_item");
            if (mainItem.isEmpty()) mainItem = extractJsonString(inbound, "main_hand_item");
            String offItem = extractJsonString(inbound, "mapped_off_hand_item");
            if (offItem.isEmpty()) offItem = extractJsonString(inbound, "off_hand_item");
            int mainCount = (int) extractJsonLong(inbound, "main_hand_count", 1);
            int offCount = (int) extractJsonLong(inbound, "off_hand_count", 0);
            int slot = (int) extractJsonLong(inbound, "slot", 0);
            String hotbar = extractJsonString(inbound, "hotbar");
            boolean degraded = inbound.contains("\"degraded\":true");
            latestMirrorMainItem = mainItem;
            latestMirrorMainCount = mainCount;
            latestMirrorOffItem = offItem;
            latestMirrorOffCount = offCount;
            latestMirrorSlot = slot;
            latestMirrorHotbar = hotbar;
            latestMirrorItemSeq = seq;
            boolean applied = false;
            if (neoforgeInWorld) {
                appliedMirrorItemSeq = seq;
                applyNeoForgeMirrorItems(mainItem, mainCount, offItem, offCount, slot);
                applied = true;
            }
            agentLog("[CombinerBusAgent][NeoForgeMirror] Applied item_sync seq=" + seq + " slot=" + slot + " main=" + mainItem + "x" + mainCount + " off=" + offItem + "x" + offCount + " degraded=" + degraded + " applied=" + applied);
            String ack = String.format(
                "{\"type\":\"item_sync_ack\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"seq\":%d,\"applied\":%s}\n",
                escapeJson(activeSessionId), activeEpoch, seq, applied
            );
            writeLine(ch, ack);
        } else if (inbound.contains("\"type\":\"block_sync\"") && "neoforge".equals(activeLoader)) {
            long seq = extractJsonLong(inbound, "seq", 0);
            String msgSession = extractJsonString(inbound, "session_id");
            long msgWorldEpoch = extractJsonLong(inbound, "world_epoch", extractJsonLong(inbound, "authority_epoch", activeEpoch));
            String msgDimension = extractJsonString(inbound, "dimension_id");
            String localDimension = latestPlayerWorldId != null ? latestPlayerWorldId : "";
            boolean sessionMismatch = !msgSession.isEmpty() && !activeSessionId.isEmpty() && !msgSession.equals(activeSessionId);
            boolean epochMismatch = msgWorldEpoch != activeEpoch;
            boolean dimensionMismatch = !msgDimension.isEmpty() && !localDimension.isEmpty() && !localDimension.startsWith(msgDimension);
            if (sessionMismatch || epochMismatch || dimensionMismatch) {
                agentLog("[CombinerBusAgent][NeoForgeMirror] Rejected block_sync seq=" + seq + " reason=identity_mismatch session=" + msgSession + " epoch=" + msgWorldEpoch + " dim=" + msgDimension + " localDim=" + localDimension);
                String ack = String.format(
                    "{\"type\":\"block_sync_ack\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"world_epoch\":%d,\"seq\":%d,\"applied\":false,\"status\":\"rejected_dimension_or_epoch\",\"retry\":false}\n",
                    escapeJson(activeSessionId), activeEpoch, activeEpoch, seq
                );
                writeLine(ch, ack);
                return activeEpoch;
            }
            String blockId = extractJsonString(inbound, "mapped_block_id");
            if (blockId.isEmpty()) blockId = extractJsonString(inbound, "block_id");
            long bx = extractJsonLong(inbound, "bx", 0);
            long by = extractJsonLong(inbound, "by", 0);
            long bz = extractJsonLong(inbound, "bz", 0);
            boolean degraded = inbound.contains("\"degraded\":true");
            boolean proxyBroken = inbound.contains("\"proxy_broken\":true");
            String props = extractJsonString(inbound, "props");
            String effectiveProps = degraded ? "" : props;
            if (ModBlockProxyHelper.shouldProtectNeoForgeModBlock((int) bx, (int) by, (int) bz, blockId, proxyBroken)) {
                String ack = String.format(
                    "{\"type\":\"block_sync_ack\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"world_epoch\":%d,\"seq\":%d,\"applied\":false,\"status\":\"protected\",\"retry\":false}\n",
                    escapeJson(activeSessionId), activeEpoch, activeEpoch, seq
                );
                writeLine(ch, ack);
                agentLog("[CombinerBusAgent][NeoForgeMirror] Protected mod block seq=" + seq + " pos=(" + bx + "," + by + "," + bz + ") block=" + blockId + " status=protected");
            } else if (neoforgeInWorld) {
                final String ackSessionId = activeSessionId;
                final long ackEpoch = activeEpoch;
                final long ackSeq = seq;
                final String ackBlockId = blockId;
                final String ackProps = props;
                final boolean ackDegraded = degraded;
                applyNeoForgeMirrorBlock((int) bx, (int) by, (int) bz, blockId, effectiveProps, appliedOk -> {
                    agentLog("[CombinerBusAgent][NeoForgeMirror] Applied block_sync seq=" + ackSeq + " pos=(" + bx + "," + by + "," + bz + ") block=" + ackBlockId + (ackProps.isEmpty() || ackDegraded ? "" : "[" + ackProps + "]") + " degraded=" + ackDegraded + " applied=" + appliedOk);
                    String ack = String.format(
                        "{\"type\":\"block_sync_ack\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"seq\":%d,\"applied\":%s}\n",
                        escapeJson(ackSessionId), ackEpoch, ackSeq, appliedOk
                    );
                    try {
                        writeLine(ch, ack);
                    } catch (Throwable ignored) {
                    }
                });
            } else {
                queuePendingNeoForgeBlockSync((int) bx, (int) by, (int) bz, blockId, effectiveProps, msgSession, msgWorldEpoch, msgDimension);
                agentLog("[CombinerBusAgent][NeoForgeMirror] Deferred block_sync seq=" + seq + " pos=(" + bx + "," + by + "," + bz + ") block=" + blockId + " status=deferred retry=true");
                String ack = String.format(
                    "{\"type\":\"block_sync_ack\",\"broadcast\":true,\"loader\":\"neoforge\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"world_epoch\":%d,\"seq\":%d,\"applied\":false,\"status\":\"deferred\",\"retry\":true}\n",
                    escapeJson(activeSessionId), activeEpoch, activeEpoch, seq
                );
                writeLine(ch, ack);
            }
        } else if (inbound.contains("\"type\":\"mechanical_probe\"") && "neoforge".equals(activeLoader)) {
            latestMirrorCreatePresent = inbound.contains("\"create_runtime_present\":true");
            if (!latestMirrorCreatePresent) {
                latestMirrorMechSummary = "Create: OFF (Mock)";
            }
            agentLog("[CombinerBusAgent][NeoForgeMirror] Recv mechanical_probe create_runtime_present=" + latestMirrorCreatePresent);
        } else if (inbound.contains("\"type\":\"mechanical_state\"") && "neoforge".equals(activeLoader)) {
            String sid = extractJsonString(inbound, "structure_id");
            double rpm = extractJsonDouble(inbound, "rpm", 0.0);
            double stress = extractJsonDouble(inbound, "stress_su", 0.0);
            double cap = extractJsonDouble(inbound, "capacity_su", 0.0);
            boolean over = inbound.contains("\"overstressed\":true");
            latestMirrorCreatePresent = true;
            latestMirrorMechSummary = String.format(
                java.util.Locale.ROOT,
                "%s %.0fRPM %.0f/%.0fSU%s",
                sid.isEmpty() ? "unknown" : sid,
                rpm,
                stress,
                cap,
                over ? " OVER" : ""
            );
            long mcCount = neoforgeMechRecvCount.incrementAndGet();
            if (mcCount == 1 || mcCount % 20 == 0) {
                agentLog("[CombinerBusAgent][NeoForgeMirror] Recv mechanical_state count=" + mcCount + " summary=" + latestMirrorMechSummary);
            }
        } else if ("neoforge".equals(activeLoader) && ContainerSyncBridge.handleNeoForgeInbound(inbound)) {
            return lastPlayerSeq;
        } else if ("neoforge".equals(activeLoader)
                && (inbound.contains("\"type\":\"drop_spawn\"")
                    || inbound.contains("\"type\":\"drop_update\"")
                    || inbound.contains("\"type\":\"drop_despawn\"")
                    || inbound.contains("\"type\":\"drop_pickup_ack\""))) {
            CombatDropSyncBridge.handleNeoForgeInbound(ch, inbound, activeSessionId, activeEpoch);
            return lastPlayerSeq;
        } else if ("fabric".equals(activeLoader) && inbound.contains("\"type\":\"mod_block_proxy\"")) {
            ModBlockProxyHelper.handleFabricInbound(inbound, fabricBlockCache, fabricBlockStateCache);
            return lastPlayerSeq;
        } else if ("neoforge".equals(activeLoader) && inbound.contains("\"type\":\"craft_grant\"")) {
            CraftRegistryBridge.handleNeoForgeInbound(ch, inbound, activeSessionId, activeEpoch);
            return lastPlayerSeq;
        } else if ("fabric".equals(activeLoader) && inbound.contains("\"type\":\"drop_pickup_intent\"")) {
            CombatDropSyncBridge.handleFabricInbound(ch, inbound, activeSessionId, activeEpoch);
            return lastPlayerSeq;
        } else if ("fabric".equals(activeLoader)
                && (inbound.contains("\"type\":\"craft_reserve\"")
                    || inbound.contains("\"type\":\"craft_commit\"")
                    || inbound.contains("\"type\":\"craft_rollback\""))) {
            CraftRegistryBridge.handleFabricInbound(ch, inbound, activeSessionId, activeEpoch);
            return lastPlayerSeq;
        } else if (inbound.contains("\"type\":\"interact_intent\"") && "fabric".equals(activeLoader)) {
            String reqId = extractJsonString(inbound, "request_id");
            String action = extractJsonString(inbound, "action");
            String targetId = extractJsonString(inbound, "target_id");
            String itemId = extractJsonString(inbound, "item_id");
            boolean inWorld = fabricInWorldFlag || !lastBlockSyncKey.isEmpty() || !lastItemSyncKey.isEmpty();
            boolean accepted = !reqId.isEmpty() && inWorld;
            String reason = reqId.isEmpty() ? "missing_request_id" : (inWorld ? "ok" : "fabric_not_in_world");
            agentLog(
                "[CombinerBusAgent][Fabric] interact_intent req=" + reqId
                + " action=" + (action.isEmpty() ? "right_click_block" : action)
                + " target=" + targetId
                + (itemId.isEmpty() ? "" : " item=" + itemId)
                + " accepted=" + accepted
                + " reason=" + reason
            );
            String ack = String.format(
                "{\"type\":\"interact_ack\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"request_id\":\"%s\",\"target_id\":\"%s\",\"accepted\":%s,\"reason\":\"%s\"}\n",
                escapeJson(activeSessionId), activeEpoch, escapeJson(reqId), escapeJson(targetId), accepted, reason
            );
            writeLine(ch, ack);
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

            float hp = toFloat(invokeNoArg(player, "getHealth", "method_6032"));
            Object foodData = invokeNoArg(player, "getFoodData", "method_7344");
            int food = foodData != null ? toInt(invokeNoArg(foodData, "getFoodLevel", "method_7586")) : 20;
            int xpLevel = toInt(getFieldValue(player, "experienceLevel", "field_7520"));
            float xpProg = toFloat(getFieldValue(player, "experienceProgress", "field_7510"));
            int xpTotal = toInt(getFieldValue(player, "totalExperience", "field_7495"));
            long dayTime = toLong(invokeNoArg(level, "getDayTime", "method_8532"));

            return String.format(java.util.Locale.ROOT,
                "{\"type\":\"player_sync\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"world_id\":\"%s\",\"player_uuid\":\"%s\",\"x\":%.4f,\"y\":%.4f,\"z\":%.4f,\"yaw\":%.2f,\"pitch\":%.2f,\"vx\":%.4f,\"vy\":%.4f,\"vz\":%.4f,\"on_ground\":%s,\"alive\":%s,\"hp\":%.2f,\"food\":%d,\"xp_level\":%d,\"xp_prog\":%.4f,\"xp_total\":%d,\"day_time\":%d,\"seq\":%d,\"ts_ms\":%d}\n",
                escapeJson(activeSessionId),
                activeEpoch,
                escapeJson(worldId),
                escapeJson(String.valueOf(uuidObj)),
                x, y, z, yaw, pitch, vx, vy, vz, onGround, alive, hp, food, xpLevel, xpProg, xpTotal, dayTime, seq, System.currentTimeMillis()
            );
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static void sampleAndSendFabricEntities(SocketChannel ch, Map<String, String> tracked, boolean forceRefresh) {
        if (ch == null || !fabricEntitySampling.compareAndSet(false, true)) {
            return;
        }
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) {
                fabricEntitySampling.set(false);
                return;
            }
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) {
                fabricEntitySampling.set(false);
                return;
            }
            Runnable task = () -> {
                try {
                    if (forceRefresh) {
                        tracked.clear();
                    }
                    Object player = getFieldValue(mc, "player", "field_1724");
                    Object level = getFieldValue(mc, "level", "field_1687");
                    if (player == null || level == null) return;

                    Class<?> livingClass = findLoadedClass("net.minecraft.world.entity.LivingEntity", "net.minecraft.class_1309");
                    if (livingClass == null) return;
                    Object entitiesObj = invokeNoArg(level, "entitiesForRendering", "method_18112");
                    if (!(entitiesObj instanceof Iterable<?> iterable)) return;

                    double px = toDouble(invokeNoArg(player, "getX", "method_23317"));
                    double py = toDouble(invokeNoArg(player, "getY", "method_23318"));
                    double pz = toDouble(invokeNoArg(player, "getZ", "method_23321"));
                    String worldId = extractWorldId(mc, level);

                    java.util.List<Object[]> candidates = new java.util.ArrayList<>();
                    for (Object e : iterable) {
                        if (e == null || e == player || !livingClass.isInstance(e)) continue;
                        if (Boolean.FALSE.equals(invokeNoArg(e, "isAlive", "method_5805"))) continue;
                        double ex = toDouble(invokeNoArg(e, "getX", "method_23317"));
                        double ey = toDouble(invokeNoArg(e, "getY", "method_23318"));
                        double ez = toDouble(invokeNoArg(e, "getZ", "method_23321"));
                        double dx = ex - px, dy = ey - py, dz = ez - pz;
                        double distSq = dx * dx + dy * dy + dz * dz;
                        if (distSq > 64.0 * 64.0) continue;
                        candidates.add(new Object[]{distSq, e, ex, ey, ez});
                    }
                    candidates.sort((a, b) -> Double.compare((Double) a[0], (Double) b[0]));

                    Map<String, String> current = new HashMap<>();
                    int count = 0;
                    for (Object[] cand : candidates) {
                        if (++count > 48) break;
                        Object e = cand[1];
                        double ex = (Double) cand[2];
                        double ey = (Double) cand[3];
                        double ez = (Double) cand[4];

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
                        String sig = String.format(java.util.Locale.ROOT, "%.1f,%.1f,%.1f,%.0f,%.0f,%.1f", ex, ey, ez, yaw, pitch, hp);
                        current.put(eid, sig);

                        String prevSig = tracked.get(eid);
                        if (prevSig == null) {
                            long seq = fabricEntitySeq.incrementAndGet();
                            String msg = String.format(java.util.Locale.ROOT,
                                "{\"type\":\"monster_spawn\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"world_id\":\"%s\",\"entity_id\":\"%s\",\"entity_type\":\"%s\",\"x\":%.4f,\"y\":%.4f,\"z\":%.4f,\"yaw\":%.2f,\"pitch\":%.2f,\"hp\":%.2f,\"max_hp\":%.2f,\"seq\":%d}\n",
                                escapeJson(activeSessionId), activeEpoch, escapeJson(worldId), escapeJson(eid), escapeJson(etype),
                                ex, ey, ez, yaw, pitch, hp, maxHp, seq
                            );
                            writeLine(ch, msg);
                        } else if (!prevSig.equals(sig)) {
                            long seq = fabricEntitySeq.incrementAndGet();
                            String msg = String.format(java.util.Locale.ROOT,
                                "{\"type\":\"monster_update\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"world_id\":\"%s\",\"entity_id\":\"%s\",\"entity_type\":\"%s\",\"x\":%.4f,\"y\":%.4f,\"z\":%.4f,\"yaw\":%.2f,\"pitch\":%.2f,\"hp\":%.2f,\"max_hp\":%.2f,\"seq\":%d}\n",
                                escapeJson(activeSessionId), activeEpoch, escapeJson(worldId), escapeJson(eid), escapeJson(etype),
                                ex, ey, ez, yaw, pitch, hp, maxHp, seq
                            );
                            writeLine(ch, msg);
                        }
                    }
                    for (String oldId : new java.util.ArrayList<>(tracked.keySet())) {
                        if (!current.containsKey(oldId)) {
                            long seq = fabricEntitySeq.incrementAndGet();
                            String msg = String.format(java.util.Locale.ROOT,
                                "{\"type\":\"monster_remove\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"entity_id\":\"%s\",\"seq\":%d}\n",
                                escapeJson(activeSessionId), activeEpoch, escapeJson(oldId), seq
                            );
                            writeLine(ch, msg);
                        }
                    }
                    tracked.clear();
                    tracked.putAll(current);
                } catch (Throwable ignored) {
                } finally {
                    fabricEntitySampling.set(false);
                }
            };
            Object dispatched = invokeOneArg(mc, task, "execute", "method_40000");
            if (dispatched == null) {
                fabricEntitySampling.set(false);
            }
        } catch (Throwable ignored) {
            fabricEntitySampling.set(false);
        }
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
                if (seq == 1 || seq % 40 == 0) {
                    agentLog("[CombinerBusAgent][NeoForgeMirror] mcClass not found yet at seq=" + seq);
                }
                playerApplyScheduled.set(false);
                return;
            }
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) {
                if (seq == 1 || seq % 40 == 0) {
                    agentLog("[CombinerBusAgent][NeoForgeMirror] Minecraft.getInstance() is null at seq=" + seq);
                }
                playerApplyScheduled.set(false);
                return;
            }
            var execMethod = findAccessibleMethod(mc.getClass(), "execute", Runnable.class);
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
                        neoforgeInitialPoseSynced = false;
                        return;
                    }
                    neoforgeInWorld = true;
                    String localWorld = extractWorldId(mc, level);
                    boolean applied = false;
                    String remoteDim = wid.contains("@") ? wid.substring(0, wid.indexOf('@')) : wid;
                    String localDim = localWorld.contains("@") ? localWorld.substring(0, localWorld.indexOf('@')) : localWorld;
                    if (talive && (remoteDim.isEmpty() || remoteDim.equals(localDim))) {
                        double nx = tx;
                        double ny = ty;
                        double nz = tz;
                        if (ModBlockProxyHelper.isNeoForgeUserControlling(mc, neoforgeInitialPoseSynced)) {
                            // Pause camera/position lock while user actively builds Create machines in NeoForge!
                            invokeMethod(player, "setNoGravity", new Class<?>[]{boolean.class}, new Object[]{false});
                            applied = true;
                        } else {
                        // 1. Update client LocalPlayer + old interpolation fields (xo, yo, zo, yRotO, xRotO)
                        double cx = toDouble(invokeNoArg(player, "getX", "method_23317"));
                        double cy = toDouble(invokeNoArg(player, "getY", "method_23318"));
                        double cz = toDouble(invokeNoArg(player, "getZ", "method_23321"));
                        double distSq = (tx - cx) * (tx - cx) + (ty - cy) * (ty - cy) + (tz - cz) * (tz - cz);

                        // Sync NeoForge IntegratedServer's ServerPlayer only on large jumps or every 10 frames
                        // so conn.teleport() doesn't spam ClientboundPlayerPositionPacket every 50ms and stutter the camera.
                        if (distSq > 9.0 || mirrorDiagCount % 10 == 0) {
                            syncNeoForgeIntegratedServerPlayer(mc, tx, ty, tz, tyaw, tpitch);
                        }

                        nx = distSq > 16.0 ? tx : cx + (tx - cx) * 0.75;
                        ny = distSq > 16.0 ? ty : cy + (ty - cy) * 0.75;
                        nz = distSq > 16.0 ? tz : cz + (tz - cz) * 0.75;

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

                        // Apply authoritative player stats (HP, food, XP) from Fabric safely
                        try {
                            if (latestMirrorHp >= 0.0f) {
                                invokeMethod(player, "setHealth", new Class<?>[]{float.class}, new Object[]{latestMirrorHp});
                            }
                            if (latestMirrorFood >= 0) {
                                Object fd = invokeNoArg(player, "getFoodData", "method_7344");
                                if (fd != null) {
                                    invokeMethod(fd, "setFoodLevel", new Class<?>[]{int.class}, new Object[]{latestMirrorFood});
                                }
                            }
                            if (latestMirrorXpLevel >= 0) {
                                setIntField(player, latestMirrorXpLevel, "experienceLevel", "field_7520");
                            }
                            if (latestMirrorXpProg >= 0.0f) {
                                setFloatField(player, "experienceProgress", "field_7510", latestMirrorXpProg);
                            }
                            if (latestMirrorXpTotal >= 0) {
                                setIntField(player, latestMirrorXpTotal, "totalExperience", "field_7495");
                            }
                        } catch (Throwable ignored) {
                        }
                        if (latestMirrorDayTime >= 0L && mirrorDiagCount % 40 == 0) {
                            final long targetDt = latestMirrorDayTime;
                            try {
                                Object levelData = invokeNoArg(level, "getLevelData", "method_8401");
                                long curDt = -1L;
                                Object dtObj = invokeNoArg(level, "getDayTime", "method_8532");
                                if (dtObj instanceof Number n) {
                                    curDt = n.longValue();
                                } else if (levelData != null) {
                                    Object ldDt = invokeNoArg(levelData, "getDayTime", "method_217");
                                    if (ldDt instanceof Number n2) {
                                        curDt = n2.longValue();
                                    }
                                }
                                if (curDt < 0L || Math.abs(curDt - targetDt) > 40L) {
                                    if (levelData != null) {
                                        invokeMethod(levelData, "setDayTime", new Class<?>[]{long.class}, new Object[]{targetDt});
                                    }
                                    // Also update NeoForge's integrated ServerLevel so its periodic
                                    // ClientboundSetTimePacket doesn't overwrite client dayTime and flicker the sky.
                                    Object server = invokeNoArg(mc, "getSingleplayerServer", "method_1576");
                                    if (server != null) {
                                        Runnable timeTask = () -> {
                                            try {
                                                Object allLevels = invokeNoArg(server, "getAllLevels", "method_3738");
                                                if (allLevels instanceof Iterable<?> lvls) {
                                                    for (Object sl : lvls) {
                                                        if (sl != null) {
                                                            invokeMethod(sl, "setDayTime", new Class<?>[]{long.class}, new Object[]{targetDt});
                                                        }
                                                    }
                                                } else {
                                                    Object playerList = invokeNoArg(server, "getPlayerList", "method_3760");
                                                    Object playersObj = playerList != null ? invokeNoArg(playerList, "getPlayers", "method_14571") : null;
                                                    if (playersObj instanceof java.util.List<?> list && !list.isEmpty()) {
                                                        Object sp = list.get(0);
                                                        Object sl = sp != null ? invokeNoArg(sp, "serverLevel", "method_51469") : null;
                                                        if (sl != null) {
                                                            invokeMethod(sl, "setDayTime", new Class<?>[]{long.class}, new Object[]{targetDt});
                                                        }
                                                    }
                                                }
                                            } catch (Throwable ignored) {
                                            }
                                        };
                                        invokeOneArg(server, timeTask, "execute", "method_18854");
                                    }
                                }
                            } catch (Throwable ignored) {
                            }
                        }
                        setFloatField(player, "xRotLast", "field_3925", tpitch);
                        neoforgeInitialPoseSynced = true;
                        }
                        applied = true;
                        long diag = ++mirrorDiagCount;
                        if (diag == 1 || diag % 40 == 0) {
                            agentLog(String.format(
                                java.util.Locale.ROOT,
                                "[CombinerBusAgent][NeoForgeMirror] Applied player_sync seq=%d pos=(%.2f, %.2f, %.2f) yaw=%.1f pitch=%.1f localWorld=%s remoteWorld=%s",
                                tseq, nx, ny, nz, tyaw, tpitch, localWorld, wid
                            ));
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
                    agentLog("[CombinerBusAgent][NeoForgeMirror] applyPlayer error: " + t);
                } finally {
                    playerApplyScheduled.set(false);
                }
            });
        } catch (Throwable t) {
            playerApplyScheduled.set(false);
            agentLog("[CombinerBusAgent][NeoForgeMirror] schedulePlayer error: " + t);
        }
    }

    private static void syncNeoForgeIntegratedServerPlayer(Object mc, double x, double y, double z, float yaw, float pitch) {
        try {
            Object server = invokeNoArg(mc, "getSingleplayerServer", "method_1576");
            if (server == null) return;
            var execMethod = findAccessibleMethod(server.getClass(), "execute", Runnable.class);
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
            var execMethod = findAccessibleMethod(mc.getClass(), "execute", Runnable.class);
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
                                agentLog(String.format(
                                    java.util.Locale.ROOT,
                                    "[CombinerBusAgent][NeoForgeMirror] Spawned mirror entity type=%s id=%d pos=(%.1f, %.1f, %.1f)",
                                    entityType, assignedId, x, y, z
                                ));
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
                    agentLog("[CombinerBusAgent][NeoForgeMirror] upsertEntity error: " + t);
                }
            });
        } catch (Throwable t) {
            agentLog("[CombinerBusAgent][NeoForgeMirror] scheduleEntity error: " + t);
        }
    }

    static Object createEntityFromType(Object entityType, Object level) {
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
            var execMethod = findAccessibleMethod(mc.getClass(), "execute", Runnable.class);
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
            var execMethod = findAccessibleMethod(mc.getClass(), "execute", Runnable.class);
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

    static Object invokeMethod(Object target, String name, Class<?>[] paramTypes, Object[] args) {
        try {
            var m = findAccessibleMethod(target.getClass(), name, paramTypes);
            Object res = m.invoke(target, args);
            return m.getReturnType() == void.class ? Boolean.TRUE : res;
        } catch (Throwable ignored) {
            return null;
        }
    }

    static Object invokeStaticMethod(Class<?> cls, String name, Class<?>[] paramTypes, Object[] args) {
        try {
            var m = findAccessibleMethod(cls, name, paramTypes);
            Object res = m.invoke(null, args);
            return m.getReturnType() == void.class ? Boolean.TRUE : res;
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
        while (end < json.length()) {
            char ch = json.charAt(end);
            if (Character.isDigit(ch) || ch == '-' || ch == '+' || ch == '.' || ch == 'e' || ch == 'E') {
                end++;
            } else {
                break;
            }
        }
        if (end == start) return fallback;
        try {
            return Double.parseDouble(json.substring(start, end));
        } catch (NumberFormatException e) {
            return fallback;
        }
    }

    static Class<?> findLoadedClass(String primary, String intermediary) {
        Class<?> cached = CLASS_CACHE.get(primary);
        if (cached != null) return cached;

        // 1. Direct gameClassLoader captured by ClassFileTransformer when net/minecraft/* loaded
        ClassLoader gcl = gameClassLoader;
        if (gcl != null) {
            for (String name : new String[]{primary, intermediary}) {
                try {
                    Class<?> found = Class.forName(name, false, gcl);
                    CLASS_CACHE.put(primary, found);
                    return found;
                } catch (Throwable ignored) {
                }
            }
        }

        // 2. Any candidate TransformingClassLoader / ModuleClassLoader seen so far
        for (ClassLoader candCl : CANDIDATE_CLASSLOADERS) {
            if (candCl == null || candCl == gcl) continue;
            for (String name : new String[]{primary, intermediary}) {
                try {
                    Class<?> found = Class.forName(name, false, candCl);
                    gameClassLoader = candCl;
                    CLASS_CACHE.put(primary, found);
                    return found;
                } catch (Throwable ignored) {
                }
            }
        }

        // 3. Thread context ClassLoaders across all live threads (0 JVMTI safepoint risk, never calls getAllLoadedClasses!)
        for (Thread t : Thread.getAllStackTraces().keySet()) {
            if (t == null) continue;
            ClassLoader tcl = t.getContextClassLoader();
            if (tcl == null) continue;
            CANDIDATE_CLASSLOADERS.add(tcl);
            for (String cand : new String[]{primary, intermediary}) {
                try {
                    Class<?> probe = Class.forName(cand, false, tcl);
                    gameClassLoader = tcl;
                    CLASS_CACHE.put(primary, probe);
                    return probe;
                } catch (Throwable ignored) {
                }
            }
        }
        return null;
    }

    static Object invokeStaticNoArg(Class<?> cls, String m1, String m2) {
        for (String name : new String[]{m1, m2}) {
            try {
                var m = findAccessibleMethod(cls, name);
                return m.invoke(null);
            } catch (Throwable ignored) {}
        }
        return null;
    }

    static Object invokeNoArg(Object target, String m1, String m2) {
        for (String name : new String[]{m1, m2}) {
            try {
                var m = findAccessibleMethod(target.getClass(), name);
                return m.invoke(target);
            } catch (Throwable ignored) {}
        }
        return null;
    }

    static Object getFieldValue(Object target, String f1, String f2) {
        for (String name : new String[]{f1, f2}) {
            Class<?> c = target.getClass();
            while (c != null) {
                ensureModuleAccess(c);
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
                ensureModuleAccess(c);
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
                ensureModuleAccess(c);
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
                ensureModuleAccess(c);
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

    static double toDouble(Object v) {
        return v instanceof Number ? ((Number) v).doubleValue() : 0.0;
    }

    static float toFloat(Object v) {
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

    static Object getStaticField(Class<?> cls, String... names) {
        if (cls == null) return null;
        ensureModuleAccess(cls);
        for (String name : names) {
            try {
                java.lang.reflect.Field f = cls.getField(name);
                return f.get(null);
            } catch (Throwable ignored) {
            }
            try {
                java.lang.reflect.Field f = cls.getDeclaredField(name);
                f.setAccessible(true);
                return f.get(null);
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static String sampleRegistrySync() {
        try {
            Class<?> regClass = findLoadedClass("net.minecraft.core.registries.BuiltInRegistries", "net.minecraft.class_7923");
            if (regClass == null) return null;
            Object itemReg = getStaticField(regClass, "ITEM", "field_41178");
            Object blockReg = getStaticField(regClass, "BLOCK", "field_41175");
            if (itemReg == null && blockReg == null) return null;

            java.util.LinkedHashSet<String> modIds = new java.util.LinkedHashSet<>();
            java.util.ArrayList<String> modItems = new java.util.ArrayList<>();
            java.util.ArrayList<String> modBlocks = new java.util.ArrayList<>();
            int vanillaItems = collectRegistryIds(itemReg, modIds, modItems);
            int vanillaBlocks = collectRegistryIds(blockReg, modIds, modBlocks);
            if (vanillaItems == 0 && vanillaBlocks == 0 && modItems.isEmpty() && modBlocks.isEmpty()) {
                return null;
            }

            StringBuilder sb = new StringBuilder(512);
            sb.append("{\"type\":\"registry_sync\",\"broadcast\":true,\"loader\":\"").append(escapeJson(activeLoader))
              .append("\",\"session_id\":\"").append(escapeJson(activeSessionId))
              .append("\",\"authority_epoch\":").append(activeEpoch)
              .append(",\"vanilla_items\":").append(vanillaItems)
              .append(",\"vanilla_blocks\":").append(vanillaBlocks)
              .append(",\"mod_ids\":");
            appendJsonStringArray(sb, modIds, 128);
            sb.append(",\"mod_items\":");
            appendJsonStringArray(sb, modItems, 2048);
            sb.append(",\"mod_blocks\":");
            appendJsonStringArray(sb, modBlocks, 2048);
            sb.append("}\n");
            return sb.toString();
        } catch (Throwable t) {
            return null;
        }
    }

    private static int collectRegistryIds(Object registry, java.util.Set<String> modIds, java.util.List<String> modEntries) {
        if (registry == null) return 0;
        Object keySetObj = invokeNoArg(registry, "keySet", "method_10235");
        if (!(keySetObj instanceof java.util.Set<?>)) return 0;
        int vanillaCount = 0;
        for (Object key : (java.util.Set<?>) keySetObj) {
            if (key == null) continue;
            String id = key.toString();
            int colon = id.indexOf(':');
            String ns = colon > 0 ? id.substring(0, colon) : "minecraft";
            if ("minecraft".equals(ns)) {
                vanillaCount++;
            } else {
                modIds.add(ns);
                modEntries.add(id);
            }
        }
        return vanillaCount;
    }

    private static void appendJsonStringArray(StringBuilder sb, java.util.Collection<String> items, int limit) {
        sb.append('[');
        int count = 0;
        for (String item : items) {
            if (count >= limit) break;
            if (count > 0) sb.append(',');
            sb.append('"').append(escapeJson(item)).append('"');
            count++;
        }
        sb.append(']');
    }

    private static void queuePendingNeoForgeBlockSync(int bx, int by, int bz, String blockId, String props) {
        queuePendingNeoForgeBlockSync(bx, by, bz, blockId, props, activeSessionId, activeEpoch, latestPlayerWorldId);
    }

    private static void queuePendingNeoForgeBlockSync(
        int bx,
        int by,
        int bz,
        String blockId,
        String props,
        String sessionId,
        long worldEpoch,
        String dimensionId
    ) {
        String key = bx + "," + by + "," + bz;
        synchronized (pendingNeoForgeBlockSyncs) {
            pendingNeoForgeBlockSyncs.put(
                key,
                new String[]{
                    blockId,
                    props != null ? props : "",
                    sessionId != null ? sessionId : "",
                    Long.toString(worldEpoch),
                    dimensionId != null ? dimensionId : ""
                }
            );
            while (pendingNeoForgeBlockSyncs.size() > PENDING_BLOCK_SYNC_MAX) {
                java.util.Iterator<String> it = pendingNeoForgeBlockSyncs.keySet().iterator();
                if (!it.hasNext()) break;
                it.next();
                it.remove();
            }
        }
    }

    private static void flushPendingNeoForgeBlockSyncs() {
        java.util.List<java.util.Map.Entry<String, String[]>> batch;
        synchronized (pendingNeoForgeBlockSyncs) {
            if (pendingNeoForgeBlockSyncs.isEmpty()) return;
            batch = new java.util.ArrayList<>(pendingNeoForgeBlockSyncs.entrySet());
            pendingNeoForgeBlockSyncs.clear();
        }
        int replayed = 0;
        int dropped = 0;
        String localDim = latestPlayerWorldId != null ? latestPlayerWorldId : "";
        for (java.util.Map.Entry<String, String[]> entry : batch) {
            String[] parts = entry.getKey().split(",");
            if (parts.length != 3) continue;
            try {
                int bx = Integer.parseInt(parts[0]);
                int by = Integer.parseInt(parts[1]);
                int bz = Integer.parseInt(parts[2]);
                String[] val = entry.getValue();
                String sess = val.length > 2 ? val[2] : "";
                long ep = val.length > 3 ? Long.parseLong(val[3]) : activeEpoch;
                String dim = val.length > 4 ? val[4] : "";
                boolean sessMismatch = sess.isEmpty() || activeSessionId.isEmpty() || !sess.equals(activeSessionId);
                boolean epMismatch = ep != activeEpoch;
                boolean dimMismatch = dim.isEmpty() || localDim.isEmpty() || !localDim.startsWith(dim);
                if (sessMismatch || epMismatch || dimMismatch) {
                    dropped++;
                    continue;
                }
                applyNeoForgeMirrorBlock(bx, by, bz, val[0], val[1]);
                replayed++;
            } catch (Throwable ignored) {
                dropped++;
            }
        }
        if (replayed > 0 || dropped > 0) {
            agentLog("[CombinerBusAgent][NeoForgeMirror] Flushed pending block_sync replayed=" + replayed + " dropped_stale=" + dropped);
        }
    }

    private static void sampleAndSendFabricItemAndBlock(SocketChannel ch) {
        if (!fabricItemBlockSampling.compareAndSet(false, true)) return;
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) {
                fabricItemBlockSampling.set(false);
                return;
            }
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) {
                fabricItemBlockSampling.set(false);
                return;
            }
            Runnable sampleTask = () -> {
                try {
                    sampleAndSendFabricItemAndBlockOnMainThread(mc, ch);
                } finally {
                    fabricItemBlockSampling.set(false);
                }
            };
            invokeOneArg(mc, sampleTask, "execute", "method_40000");
        } catch (Throwable ignored) {
            fabricItemBlockSampling.set(false);
        }
    }

    // Cached reflection handles for hot-path block scanning (9x6x9) and NeoForge block mirroring.
    private record CachedMethod(Class<?> targetClass, java.lang.reflect.Method method) {}
    private record CachedCtor(Class<?> targetClass, java.lang.reflect.Constructor<?> ctor) {}

    private static volatile Class<?> cachedRegClass;
    private static volatile Object cachedItemReg;
    private static volatile Object cachedBlockReg;
    private static volatile Class<?> cachedRlClass;
    private static volatile java.lang.reflect.Method cachedRlTryParse;
    private static volatile CachedCtor cachedBlockPosCtor;
    private static volatile CachedMethod cachedLevelGetBlockState;
    private static volatile CachedMethod cachedStateGetBlock;
    private static volatile CachedMethod cachedRegGetKey;
    private static volatile CachedMethod cachedClientSetBlock;
    private static volatile CachedMethod cachedServerSetBlock;

    static Class<?> getCachedRegClass() {
        Class<?> cls = cachedRegClass;
        if (cls == null) {
            cls = findLoadedClass("net.minecraft.core.registries.BuiltInRegistries", "net.minecraft.class_7923");
            if (cls != null) cachedRegClass = cls;
        }
        return cls;
    }

    private static Object getCachedItemReg(Class<?> regClass) {
        Object reg = cachedItemReg;
        if (reg == null && regClass != null) {
            reg = getStaticField(regClass, "ITEM", "field_41178");
            if (reg != null) cachedItemReg = reg;
        }
        return reg;
    }

    static Object getCachedBlockReg(Class<?> regClass) {
        Object reg = cachedBlockReg;
        if (reg == null && regClass != null) {
            reg = getStaticField(regClass, "BLOCK", "field_41175");
            if (reg != null) cachedBlockReg = reg;
        }
        return reg;
    }

    static java.lang.reflect.Method getCachedRlTryParse() {
        java.lang.reflect.Method m = cachedRlTryParse;
        if (m != null) return m;
        Class<?> rlClass = cachedRlClass;
        if (rlClass == null) {
            rlClass = findLoadedClass("net.minecraft.resources.ResourceLocation", "net.minecraft.class_2960");
            if (rlClass != null) cachedRlClass = rlClass;
        }
        if (rlClass == null) return null;
        ensureModuleAccess(rlClass);
        for (String name : new String[]{"tryParse", "method_12829"}) {
            try {
                m = rlClass.getMethod(name, String.class);
                ensureModuleAccess(m.getDeclaringClass());
                m.setAccessible(true);
                cachedRlTryParse = m;
                return m;
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    static java.lang.reflect.Constructor<?> getCachedBlockPosCtor(Object samplePos) {
        if (samplePos == null) return null;
        Class<?> cls = samplePos.getClass();
        CachedCtor entry = cachedBlockPosCtor;
        if (entry != null && entry.targetClass() == cls) return entry.ctor();
        for (Class<?> cur = cls; cur != null && cur != Object.class; cur = cur.getSuperclass()) {
            try {
                ensureModuleAccess(cur);
                java.lang.reflect.Constructor<?> ctor = cur.getConstructor(int.class, int.class, int.class);
                ensureModuleAccess(ctor.getDeclaringClass());
                ctor.setAccessible(true);
                cachedBlockPosCtor = new CachedCtor(cls, ctor);
                return ctor;
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static java.lang.reflect.Method resolveOneArgMethod(Class<?> targetClass, Object arg, String... names) {
        ensureModuleAccess(targetClass);
        for (String name : names) {
            try {
                for (java.lang.reflect.Method m : targetClass.getMethods()) {
                    if (m.getName().equals(name) && m.getParameterCount() == 1 && m.getParameterTypes()[0].isInstance(arg)) {
                        ensureModuleAccess(m.getDeclaringClass());
                        m.setAccessible(true);
                        return m;
                    }
                }
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static java.lang.reflect.Method resolveNoArgMethod(Class<?> targetClass, String... names) {
        ensureModuleAccess(targetClass);
        for (String name : names) {
            try {
                java.lang.reflect.Method m = targetClass.getMethod(name);
                ensureModuleAccess(m.getDeclaringClass());
                m.setAccessible(true);
                return m;
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static java.lang.reflect.Method resolveSetBlockMethod(Class<?> targetClass, Object pos, Object state) {
        ensureModuleAccess(targetClass);
        for (String name : new String[]{"setBlock", "method_8652"}) {
            try {
                for (java.lang.reflect.Method m : targetClass.getMethods()) {
                    if (m.getName().equals(name) && m.getParameterCount() == 3) {
                        Class<?>[] ps = m.getParameterTypes();
                        if (ps[0].isInstance(pos) && ps[1].isInstance(state) && (ps[2] == int.class || ps[2].isInstance(Integer.valueOf(18)))) {
                            ensureModuleAccess(m.getDeclaringClass());
                            m.setAccessible(true);
                            return m;
                        }
                    }
                }
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    static Object getBlockStateFast(Object level, Object pos) {
        if (level == null || pos == null) return null;
        Class<?> cls = level.getClass();
        CachedMethod entry = cachedLevelGetBlockState;
        java.lang.reflect.Method m = (entry != null && entry.targetClass() == cls) ? entry.method() : null;
        if (m == null) {
            m = resolveOneArgMethod(cls, pos, "getBlockState", "method_8320");
            if (m != null) {
                cachedLevelGetBlockState = new CachedMethod(cls, m);
            }
        }
        if (m != null) {
            try {
                return m.invoke(level, pos);
            } catch (Throwable ignored) {
            }
        }
        return invokeOneArg(level, pos, "getBlockState", "method_8320");
    }

    static Object getBlockFast(Object blockState) {
        if (blockState == null) return null;
        Class<?> cls = blockState.getClass();
        CachedMethod entry = cachedStateGetBlock;
        java.lang.reflect.Method m = (entry != null && entry.targetClass() == cls) ? entry.method() : null;
        if (m == null) {
            m = resolveNoArgMethod(cls, "getBlock", "method_26204");
            if (m != null) {
                cachedStateGetBlock = new CachedMethod(cls, m);
            }
        }
        if (m != null) {
            try {
                return m.invoke(blockState);
            } catch (Throwable ignored) {
            }
        }
        return invokeNoArg(blockState, "getBlock", "method_26204");
    }

    static String resolveRegistryKeyFast(Object registry, Object entry, String fallback) {
        if (registry == null || entry == null) return fallback;
        Class<?> cls = registry.getClass();
        CachedMethod cached = cachedRegGetKey;
        java.lang.reflect.Method m = (cached != null && cached.targetClass() == cls) ? cached.method() : null;
        if (m == null) {
            m = resolveOneArgMethod(cls, entry, "getKey", "method_10221");
            if (m != null) {
                cachedRegGetKey = new CachedMethod(cls, m);
            }
        }
        if (m != null) {
            try {
                Object key = m.invoke(registry, entry);
                return key != null ? key.toString() : fallback;
            } catch (Throwable ignored) {
            }
        }
        return resolveRegistryKey(registry, entry, fallback);
    }

    static boolean setBlockFast(Object level, Object pos, Object state, Integer flags, boolean isServerLevel) {
        if (level == null || pos == null || state == null) return false;
        Class<?> cls = level.getClass();
        CachedMethod entry = isServerLevel ? cachedServerSetBlock : cachedClientSetBlock;
        java.lang.reflect.Method m = (entry != null && entry.targetClass() == cls) ? entry.method() : null;
        if (m == null) {
            m = resolveSetBlockMethod(cls, pos, state);
            if (m != null) {
                CachedMethod next = new CachedMethod(cls, m);
                if (isServerLevel) {
                    cachedServerSetBlock = next;
                } else {
                    cachedClientSetBlock = next;
                }
            }
        }
        if (m != null) {
            try {
                Object res = m.invoke(level, pos, state, flags);
                if (res instanceof Boolean b) {
                    return b;
                }
                return true;
            } catch (Throwable ignored) {
                return false;
            }
        }
        try {
            Object res = invokeThreeArgs(level, pos, state, flags, "setBlock", "method_8652");
            if (res instanceof Boolean b) {
                return b;
            }
            return res != null;
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static void sampleAndSendFabricItemAndBlockOnMainThread(Object mc, SocketChannel ch) {
        try {
            Object player = getFieldValue(mc, "player", "field_1724");
            Object level = getFieldValue(mc, "level", "field_1687");
            if (player == null || level == null) return;

            Class<?> regClass = getCachedRegClass();
            if (regClass == null) return;
            Object itemReg = getCachedItemReg(regClass);
            Object blockReg = getCachedBlockReg(regClass);

            // 1. Main-hand, off-hand item & selected hotbar slot
            Object mainStack = invokeNoArg(player, "getMainHandItem", "method_6047");
            Object offStack = invokeNoArg(player, "getOffhandItem", "method_6079");
            Object inv = invokeNoArg(player, "getInventory", "method_31548");
            int selectedSlot = inv != null ? toInt(getFieldValue(inv, "selected", "field_7545")) : 0;
            if (selectedSlot < 0 || selectedSlot > 8) selectedSlot = 0;
            String mainId = resolveStackItemId(itemReg, mainStack);
            int mainCount = resolveStackCount(mainStack);
            String offId = resolveStackItemId(itemReg, offStack);
            int offCount = resolveStackCount(offStack);
            StringBuilder hb = new StringBuilder(256);
            if (inv != null) {
                for (int i = 0; i < 9; i++) {
                    if (i > 0) hb.append(',');
                    Object st = invokeMethod(inv, "getItem", new Class<?>[]{int.class}, new Object[]{i});
                    if (st == null) st = invokeMethod(inv, "method_5438", new Class<?>[]{int.class}, new Object[]{i});
                    String sid = resolveStackItemId(itemReg, st);
                    int sc = resolveStackCount(st);
                    hb.append(sid).append('#').append(sc);
                }
            }
            String hotbarStr = hb.toString();
            String itemKey = selectedSlot + "@" + mainId + "#" + mainCount + "|" + offId + "#" + offCount + "|" + hotbarStr;
            if (!itemKey.equals(lastItemSyncKey)) {
                lastItemSyncKey = itemKey;
                long seq = itemBlockSeq.incrementAndGet();
                String msg = String.format(
                    "{\"type\":\"item_sync\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"slot\":%d,\"main_hand_item\":\"%s\",\"main_hand_count\":%d,\"off_hand_item\":\"%s\",\"off_hand_count\":%d,\"hotbar\":\"%s\",\"seq\":%d}\n",
                    escapeJson(activeSessionId), activeEpoch, selectedSlot, escapeJson(mainId), mainCount, escapeJson(offId), offCount, escapeJson(hotbarStr), seq
                );
                writeLine(ch, msg);
            }

            // 2. Standing block below player + nearby placement/break diff scan
            Object blockPos = invokeNoArg(player, "blockPosition", "method_24515");
            if (blockPos != null && blockReg != null) {
                Object belowPos = invokeNoArg(blockPos, "below", "method_10074");
                Object posToCheck = belowPos != null ? belowPos : blockPos;
                Object blockState = invokeOneArg(level, posToCheck, "getBlockState", "method_8320");
                if (blockState != null) {
                    Object block = invokeNoArg(blockState, "getBlock", "method_26204");
                    String blockId = resolveRegistryKey(blockReg, block, "minecraft:air");
                    String bprops = serializeBlockStateProps(blockState);
                    int bx = toInt(invokeNoArg(posToCheck, "getX", "method_10263"));
                    int by = toInt(invokeNoArg(posToCheck, "getY", "method_10264"));
                    int bz = toInt(invokeNoArg(posToCheck, "getZ", "method_10260"));
                    String blockKey = bx + "," + by + "," + bz + ":" + blockId + "[" + bprops + "]";
                    if (!blockKey.equals(lastBlockSyncKey)) {
                        lastBlockSyncKey = blockKey;
                        long seq = itemBlockSeq.incrementAndGet();
                        String msg = String.format(
                            "{\"type\":\"block_sync\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"bx\":%d,\"by\":%d,\"bz\":%d,\"block_id\":\"%s\",\"props\":\"%s\",\"seq\":%d}\n",
                            escapeJson(activeSessionId), activeEpoch, bx, by, bz, escapeJson(blockId), escapeJson(bprops), seq
                        );
                        writeLine(ch, msg);
                    }
                }

                // Scan nearby 5x4x5 volume and only emit block_sync when an already-seen coord changes
                if (fabricBlockCache.size() > 4096) {
                    fabricBlockCache.clear();
                    fabricBlockStateCache.clear();
                }
                WorldBlockReconcileHelper.tickFabricReconcile(
                    ch, activeSessionId, activeEpoch, level, blockReg, blockPos, fabricBlockCache, itemBlockSeq::incrementAndGet
                );
                int px = toInt(invokeNoArg(blockPos, "getX", "method_10263"));
                int py = toInt(invokeNoArg(blockPos, "getY", "method_10264"));
                int pz = toInt(invokeNoArg(blockPos, "getZ", "method_10260"));
                try {
                    java.lang.reflect.Constructor<?> bpCtor = getCachedBlockPosCtor(blockPos);
                    if (bpCtor == null) return;
                    StringBuilder batch = new StringBuilder();
                    int emitted = 0;
                    // Scan full player interaction reach (9x6x9, radius 4 XZ, dy -2..3)
                    // Fast path: skip unchanged BlockState singleton references before calling
                    // getBlock / registry lookup / TreeMap property serialization.
                    for (int dx = -4; dx <= 4 && emitted < 32; dx++) {
                        for (int dy = -2; dy <= 3 && emitted < 32; dy++) {
                            for (int dz = -4; dz <= 4 && emitted < 32; dz++) {
                                int cx = px + dx, cy = py + dy, cz = pz + dz;
                                String ckey = cx + "," + cy + "," + cz;
                                Object cpos = bpCtor.newInstance(cx, cy, cz);
                                Object cstate = getBlockStateFast(level, cpos);
                                if (cstate == null) continue;
                                Object prevState = fabricBlockStateCache.get(ckey);
                                if (prevState == cstate && fabricBlockCache.containsKey(ckey)) {
                                    continue;
                                }
                                Object cblock = getBlockFast(cstate);
                                String cid = resolveRegistryKeyFast(blockReg, cblock, "minecraft:air");
                                if ("minecraft:void_air".equals(cid)) continue;
                                String cprops = serializeBlockStateProps(cstate);
                                String cfull = cprops.isEmpty() ? cid : (cid + "[" + cprops + "]");
                                fabricBlockStateCache.put(ckey, cstate);
                                String prev = fabricBlockCache.put(ckey, cfull);
                                if (prev != null && !prev.equals(cfull) && !prev.startsWith("minecraft:void_air")) {
                                    emitted++;
                                    long seq = itemBlockSeq.incrementAndGet();
                                    boolean proxyBroken = ModBlockProxyHelper.consumeFabricProxyBroken(ckey, cid);
                                    appendBlockSyncJson(batch, activeSessionId, activeEpoch, cx, cy, cz, cid, cprops, seq, proxyBroken);

                                    // Atomic paired sync for beds/doors: immediately include the partner half
                                    // in the same tick using either the new state or the previous cached state.
                                    int[] pairOffset = resolvePairedTwoBlockOffset(cfull);
                                    if (pairOffset == null) {
                                        pairOffset = resolvePairedTwoBlockOffset(prev);
                                    }
                                    if (pairOffset != null) {
                                        int nx = cx + pairOffset[0];
                                        int ny = cy + pairOffset[1];
                                        int nz = cz + pairOffset[2];
                                        String nkey = nx + "," + ny + "," + nz;
                                        Object npos = bpCtor.newInstance(nx, ny, nz);
                                        Object nstate = getBlockStateFast(level, npos);
                                        if (nstate != null) {
                                            Object nblock = getBlockFast(nstate);
                                            String nid = resolveRegistryKeyFast(blockReg, nblock, "minecraft:air");
                                            if (!"minecraft:void_air".equals(nid)) {
                                                String nprops = serializeBlockStateProps(nstate);
                                                String nfull = nprops.isEmpty() ? nid : (nid + "[" + nprops + "]");
                                                fabricBlockStateCache.put(nkey, nstate);
                                                String nprev = fabricBlockCache.put(nkey, nfull);
                                                if (nprev == null || !nprev.equals(nfull)) {
                                                    long nseq = itemBlockSeq.incrementAndGet();
                                                    boolean nProxyBroken = ModBlockProxyHelper.consumeFabricProxyBroken(nkey, nid);
                                                    appendBlockSyncJson(batch, activeSessionId, activeEpoch, nx, ny, nz, nid, nprops, nseq, nProxyBroken);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if (batch.length() > 0) {
                        writeLine(ch, batch.toString());
                    }
                } catch (Throwable ignored) {
                }
            }
        } catch (Throwable ignored) {
        }
    }

    private static void applyNeoForgeMirrorBlock(int bx, int by, int bz, String blockId, String props) {
        applyNeoForgeMirrorBlock(bx, by, bz, blockId, props, null);
    }

    private static void applyNeoForgeMirrorBlock(
        int bx,
        int by,
        int bz,
        String blockId,
        String props,
        java.util.function.Consumer<Boolean> ackCallback
    ) {
        boolean scheduled = false;
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;

            Runnable task = () -> {
                boolean appliedOk = false;
                try {
                    Object level = getFieldValue(mc, "level", "field_1687");
                    Object player = getFieldValue(mc, "player", "field_1724");
                    if (level == null || player == null) return;

                    Class<?> regClass = getCachedRegClass();
                    if (regClass == null) return;

                    Object blockReg = getCachedBlockReg(regClass);
                    if (blockReg == null) return;

                    Object rl = null;
                    try {
                        java.lang.reflect.Method tryParse = getCachedRlTryParse();
                        if (tryParse != null) {
                            rl = tryParse.invoke(null, blockId);
                        }
                    } catch (Throwable ignored) {
                    }
                    if (rl == null) {
                        if (blockMirrorErrorCount.incrementAndGet() <= 10) {
                            agentLog("[CombinerBusAgent][NeoForgeMirror] Invalid block ResourceLocation: " + blockId);
                        }
                        return;
                    }

                    Object block = invokeOneArg(blockReg, rl, "getValue", "get", "method_10223");
                    if (block instanceof java.util.Optional<?> opt) {
                        block = opt.orElse(null);
                    }
                    if (block != null && block.getClass().getName().contains("Holder")) {
                        block = invokeNoArg(block, "value", "comp_349");
                    }
                    if (block == null) {
                        if (blockMirrorErrorCount.incrementAndGet() <= 10) {
                            agentLog("[CombinerBusAgent][NeoForgeMirror] Block not found in registry: " + blockId);
                        }
                        return;
                    }

                    Object blockState = invokeNoArg(block, "defaultBlockState", "method_9564");
                    if (blockState == null) return;
                    if (props != null && !props.isEmpty()) {
                        blockState = applyBlockStateProps(blockState, props);
                    }

                    Object samplePos = invokeNoArg(player, "blockPosition", "method_24515");
                    if (samplePos == null) return;
                    java.lang.reflect.Constructor<?> bpCtor = getCachedBlockPosCtor(samplePos);
                    if (bpCtor == null) return;
                    Object targetPos = bpCtor.newInstance(bx, by, bz);

                    // Skip setBlock if client already has the exact same block ID and properties
                    Object currentState = getBlockStateFast(level, targetPos);
                    String currentId = null;
                    String curProps = null;
                    if (currentState != null) {
                        Object currentBlock = getBlockFast(currentState);
                        currentId = resolveRegistryKeyFast(blockReg, currentBlock, "");
                        if (blockId.equals(currentId)) {
                            curProps = serializeBlockStateProps(currentState);
                            if ((props == null || props.isEmpty()) || props.equals(curProps)) {
                                appliedOk = true;
                                return;
                            }
                        }
                    }

                    // If removing a bed/door half, also compute its partner half from the existing NeoForge state.
                    Object pairedClearPos = null;
                    if (currentState != null && ("minecraft:air".equals(blockId) || "minecraft:cave_air".equals(blockId))) {
                        String curBlkId = currentId != null ? currentId : "";
                        String curBlkProps = curProps != null ? curProps : serializeBlockStateProps(currentState);
                        String curFull = curBlkProps.isEmpty() ? curBlkId : (curBlkId + "[" + curBlkProps + "]");
                        int[] pairOffset = resolvePairedTwoBlockOffset(curFull);
                        if (pairOffset != null) {
                            pairedClearPos = bpCtor.newInstance(bx + pairOffset[0], by + pairOffset[1], bz + pairOffset[2]);
                        }
                    }

                    // Use flag 18 (UPDATE_CLIENTS | UPDATE_KNOWN_SHAPE = 2 | 16) so two-block-tall
                    // mirrored blocks (doors, beds, tall plants) don't self-break via updateShape
                    // when their partner half hasn't been applied yet on NeoForge.
                    final Integer setBlockFlags = Integer.valueOf(18);
                    appliedOk = setBlockFast(level, targetPos, blockState, setBlockFlags, false);
                    if (pairedClearPos != null) {
                        boolean pairOk = setBlockFast(level, pairedClearPos, blockState, setBlockFlags, false);
                        appliedOk = appliedOk && pairOk;
                    }

                    // Update integrated server level on the Server thread (not client thread)
                    final Object finalBlockState = blockState;
                    final Object finalPairedClearPos = pairedClearPos;
                    Object server = invokeNoArg(mc, "getSingleplayerServer", "method_1576");
                    if (server != null) {
                        Runnable serverTask = () -> {
                            try {
                                Object playerList = invokeNoArg(server, "getPlayerList", "method_3760");
                                Object playersObj = playerList != null ? invokeNoArg(playerList, "getPlayers", "method_14571") : null;
                                if (playersObj instanceof java.util.List<?> list && !list.isEmpty()) {
                                    Object sp = list.get(0);
                                    Object serverLevel = sp != null ? invokeNoArg(sp, "serverLevel", "method_51469") : null;
                                    if (serverLevel != null) {
                                        setBlockFast(serverLevel, targetPos, finalBlockState, setBlockFlags, true);
                                        if (finalPairedClearPos != null) {
                                            setBlockFast(serverLevel, finalPairedClearPos, finalBlockState, setBlockFlags, true);
                                        }
                                    }
                                }
                            } catch (Throwable t) {
                                if (blockMirrorErrorCount.incrementAndGet() <= 10) {
                                    agentLog("[CombinerBusAgent][NeoForgeMirror] Server setBlock failed for " + blockId + " at (" + bx + "," + by + "," + bz + "): " + t);
                                }
                            }
                        };
                        invokeOneArg(server, serverTask, "execute", "method_18854");
                    }
                } catch (Throwable t) {
                    if (blockMirrorErrorCount.incrementAndGet() <= 10) {
                        agentLog("[CombinerBusAgent][NeoForgeMirror] Client setBlock failed for " + blockId + " at (" + bx + "," + by + "," + bz + "): " + t);
                    }
                } finally {
                    if (ackCallback != null) {
                        ackCallback.accept(appliedOk);
                    }
                }
            };
            invokeOneArg(mc, task, "execute", "method_40000");
            scheduled = true;
        } catch (Throwable ignored) {
        } finally {
            if (!scheduled && ackCallback != null) {
                ackCallback.accept(false);
            }
        }
    }

    private static void appendBlockSyncJson(
        StringBuilder out,
        String sessionId,
        long epoch,
        int x,
        int y,
        int z,
        String blockId,
        String props,
        long seq,
        boolean proxyBroken
    ) {
        String dimId = "minecraft:overworld";
        String lw = latestPlayerWorldId;
        if (lw != null && !lw.isEmpty()) {
            int at = lw.indexOf('@');
            dimId = at > 0 ? lw.substring(0, at) : lw;
        }
        out.append("{\"type\":\"block_sync\",\"broadcast\":true,\"loader\":\"fabric\",\"session_id\":\"")
            .append(escapeJson(sessionId))
            .append("\",\"authority_epoch\":").append(epoch)
            .append(",\"world_epoch\":").append(epoch)
            .append(",\"dimension_id\":\"").append(escapeJson(dimId))
            .append("\",\"bx\":").append(x)
            .append(",\"by\":").append(y)
            .append(",\"bz\":").append(z)
            .append(",\"block_id\":\"").append(escapeJson(blockId))
            .append("\",\"props\":\"").append(escapeJson(props))
            .append("\",\"proxy_broken\":").append(proxyBroken)
            .append(",\"seq\":").append(seq)
            .append("}\n");
    }

    /**
     * Computes the relative {dx, dy, dz} offset to the paired half of a bed or door
     * from a full block descriptor like "minecraft:orange_bed[facing=north,occupied=false,part=foot]".
     */
    static int[] resolvePairedTwoBlockOffset(String fullDesc) {
        if (fullDesc == null || fullDesc.isEmpty()) return null;
        int bracket = fullDesc.indexOf('[');
        if (bracket <= 0) return null;
        String id = fullDesc.substring(0, bracket);
        String props = fullDesc.substring(bracket + 1, fullDesc.endsWith("]") ? fullDesc.length() - 1 : fullDesc.length());
        if (id.endsWith("_door")) {
            if (props.contains("half=lower")) return new int[]{0, 1, 0};
            if (props.contains("half=upper")) return new int[]{0, -1, 0};
            return null;
        }
        if (id.endsWith("_bed")) {
            int sign = 0;
            if (props.contains("part=foot")) sign = 1;
            else if (props.contains("part=head")) sign = -1;
            if (sign == 0) return null;
            if (props.contains("facing=north")) return new int[]{0, 0, -sign};
            if (props.contains("facing=south")) return new int[]{0, 0, sign};
            if (props.contains("facing=west")) return new int[]{-sign, 0, 0};
            if (props.contains("facing=east")) return new int[]{sign, 0, 0};
        }
        return null;
    }

    private static final java.util.Map<Object, String> blockStatePropsCache = new java.util.concurrent.ConcurrentHashMap<>();

    static String serializeBlockStateProps(Object blockState) {
        if (blockState == null) return "";
        String cached = blockStatePropsCache.get(blockState);
        if (cached != null) return cached;
        try {
            Object valuesObj = invokeNoArg(blockState, "getValues", "method_11656");
            if (!(valuesObj instanceof java.util.Map<?, ?> map) || map.isEmpty()) {
                if (blockStatePropsCache.size() < 8192) {
                    blockStatePropsCache.put(blockState, "");
                }
                return "";
            }
            java.util.TreeMap<String, String> sorted = new java.util.TreeMap<>();
            for (java.util.Map.Entry<?, ?> e : map.entrySet()) {
                Object prop = e.getKey();
                Object val = e.getValue();
                if (prop == null || val == null) continue;
                Object nameObj = invokeNoArg(prop, "getName", "method_11899");
                if (nameObj == null) continue;
                String name = nameObj.toString();
                Object serVal = invokeNoArg(val, "getSerializedName", "method_15434");
                String valStr = serVal != null ? serVal.toString() : val.toString().toLowerCase(java.util.Locale.ROOT);
                sorted.put(name, valStr);
            }
            StringBuilder sb = new StringBuilder(64);
            for (java.util.Map.Entry<String, String> e : sorted.entrySet()) {
                if (sb.length() > 0) sb.append(',');
                sb.append(e.getKey()).append('=').append(e.getValue());
            }
            String result = sb.toString();
            if (blockStatePropsCache.size() >= 8192) {
                blockStatePropsCache.clear();
            }
            blockStatePropsCache.put(blockState, result);
            return result;
        } catch (Throwable ignored) {
            return "";
        }
    }

    private static Object applyBlockStateProps(Object blockState, String propsStr) {
        if (blockState == null || propsStr == null || propsStr.isEmpty()) return blockState;
        try {
            Object propsObj = invokeNoArg(blockState, "getProperties", "method_28501");
            if (!(propsObj instanceof java.util.Collection<?> props)) return blockState;
            java.util.Map<String, String> target = new java.util.HashMap<>();
            for (String pair : propsStr.split(",")) {
                int eq = pair.indexOf('=');
                if (eq > 0 && eq < pair.length() - 1) {
                    target.put(pair.substring(0, eq), pair.substring(eq + 1));
                }
            }
            Object state = blockState;
            for (Object prop : props) {
                if (prop == null) continue;
                Object nameObj = invokeNoArg(prop, "getName", "method_11899");
                if (nameObj == null) continue;
                String valStr = target.get(nameObj.toString());
                if (valStr == null) continue;
                Object optObj = invokeOneArg(prop, valStr, "getValue", "method_11900");
                if (optObj instanceof java.util.Optional<?> opt && opt.isPresent()) {
                    Object parsedVal = opt.get();
                    Object next = invokeTwoArgs(state, prop, parsedVal, "setValue", "method_11657");
                    if (next != null) state = next;
                }
            }
            return state;
        } catch (Throwable ignored) {
            return blockState;
        }
    }

    private static Object invokeThreeArgs(Object target, Object a1, Object a2, Object a3, String... names) {
        if (target == null || a1 == null || a2 == null || a3 == null) return null;
        ensureModuleAccess(target.getClass());
        for (String name : names) {
            try {
                for (java.lang.reflect.Method m : target.getClass().getMethods()) {
                    if (m.getName().equals(name) && m.getParameterCount() == 3) {
                        Class<?>[] ps = m.getParameterTypes();
                        if (ps[0].isInstance(a1) && ps[1].isInstance(a2) && (ps[2] == int.class || ps[2].isInstance(a3))) {
                            ensureModuleAccess(m.getDeclaringClass());
                            m.setAccessible(true);
                            return m.invoke(target, a1, a2, a3);
                        }
                    }
                }
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    static String resolveStackItemId(Object itemReg, Object stack) {
        if (itemReg == null || stack == null) return "minecraft:air";
        Object item = invokeNoArg(stack, "getItem", "method_7909");
        return resolveRegistryKey(itemReg, item, "minecraft:air");
    }

    private static int resolveStackCount(Object stack) {
        if (stack == null) return 0;
        return toInt(invokeNoArg(stack, "getCount", "method_7947"));
    }

    static String resolveRegistryKey(Object registry, Object entry, String fallback) {
        if (registry == null || entry == null) return fallback;
        Object key = invokeOneArg(registry, entry, "getKey", "method_10221");
        return key != null ? key.toString() : fallback;
    }

    static Object invokeOneArg(Object target, Object arg, String... names) {
        if (target == null || arg == null) return null;
        if (arg instanceof Runnable && target instanceof java.util.concurrent.Executor exec) {
            exec.execute((Runnable) arg);
            return Boolean.TRUE;
        }
        ensureModuleAccess(target.getClass());
        for (String name : names) {
            try {
                for (java.lang.reflect.Method m : target.getClass().getMethods()) {
                    if (m.getName().equals(name) && m.getParameterCount() == 1 && m.getParameterTypes()[0].isInstance(arg)) {
                        ensureModuleAccess(m.getDeclaringClass());
                        m.setAccessible(true);
                        return m.invoke(target, arg);
                    }
                }
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    static int toInt(Object o) {
        return (o instanceof Number) ? ((Number) o).intValue() : 0;
    }

    private static long toLong(Object o) {
        return (o instanceof Number) ? ((Number) o).longValue() : 0L;
    }

    private static void applyNeoForgeMirrorItems(String mainItemId, int mainCount, String offItemId, int offCount, int slot) {
        try {
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) return;
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) return;

            int safeSlot = Math.max(0, Math.min(8, slot));
            Runnable task = () -> {
                try {
                    if (ModBlockProxyHelper.isNeoForgeUserControlling(mc, neoforgeInitialPoseSynced)) {
                        // Do not overwrite NeoForge's hotbar or selected slot while user is building in NeoForge!
                        return;
                    }
                    Object player = getFieldValue(mc, "player", "field_1724");
                    if (player == null) return;
                    Class<?> regClass = findLoadedClass("net.minecraft.core.registries.BuiltInRegistries", "net.minecraft.class_7923");
                    Class<?> rlClass = findLoadedClass("net.minecraft.resources.ResourceLocation", "net.minecraft.class_2960");
                    Class<?> stackClass = findLoadedClass("net.minecraft.world.item.ItemStack", "net.minecraft.class_1799");
                    Class<?> handClass = findLoadedClass("net.minecraft.world.InteractionHand", "net.minecraft.class_1268");
                    if (regClass == null || rlClass == null || stackClass == null || handClass == null) return;

                    Object itemReg = getStaticField(regClass, "ITEM", "field_41178");
                    Object mainHand = getStaticField(handClass, "MAIN_HAND");
                    Object offHand = getStaticField(handClass, "OFF_HAND");
                    if (itemReg == null || mainHand == null || offHand == null) return;

                    Object clientInv = invokeNoArg(player, "getInventory", "method_31548");
                    setIntField(clientInv, safeSlot, "selected", "field_7545");

                    boolean fabricMainEmpty = mainCount <= 0 || "minecraft:air".equals(mainItemId) || mainItemId == null || mainItemId.isEmpty();
                    boolean keepNeoForgeModMain = fabricMainEmpty && clientInv != null && holdsNonVanillaModStack(itemReg, clientInv, safeSlot);
                    Object mainStack = keepNeoForgeModMain ? null : buildItemStack(itemReg, rlClass, stackClass, mainItemId, mainCount);
                    Object offStack = buildItemStack(itemReg, rlClass, stackClass, offItemId, offCount);

                    if (mainStack != null) {
                        invokeTwoArgs(player, mainHand, mainStack, "setItemInHand", "method_6122");
                    }
                    if (offStack != null) {
                        invokeTwoArgs(player, offHand, offStack, "setItemInHand", "method_6122");
                    }
                    String hbSnapshot = latestMirrorHotbar;
                    if (clientInv != null && hbSnapshot != null && !hbSnapshot.isEmpty()) {
                        String[] parts = hbSnapshot.split(",");
                        for (int i = 0; i < Math.min(9, parts.length); i++) {
                            int hash = parts[i].indexOf('#');
                            if (hash <= 0) continue;
                            String hid = parts[i].substring(0, hash);
                            int hc = 0;
                            try { hc = Integer.parseInt(parts[i].substring(hash + 1)); } catch (NumberFormatException ignored) {}
                            if ((hc <= 0 || "minecraft:air".equals(hid)) && holdsNonVanillaModStack(itemReg, clientInv, i)) {
                                // Preserve Create / NeoForge-only mod items placed in empty Fabric hotbar slots!
                                continue;
                            }
                            Object hStack = buildItemStack(itemReg, rlClass, stackClass, hid, hc);
                            if (hStack != null) {
                                invokeMethod(clientInv, "setItem", new Class<?>[]{int.class, stackClass}, new Object[]{i, hStack});
                            }
                        }
                    }

                    // Also update integrated server player on the Server thread
                    Object server = invokeNoArg(mc, "getSingleplayerServer", "method_1576");
                    if (server != null) {
                        Runnable serverTask = () -> {
                            try {
                                Object playerList = invokeNoArg(server, "getPlayerList", "method_3760");
                                Object playersObj = playerList != null ? invokeNoArg(playerList, "getPlayers", "method_14571") : null;
                                if (playersObj instanceof java.util.List<?> list && !list.isEmpty()) {
                                    Object sp = list.get(0);
                                    if (sp != null) {
                                        Object spInv = invokeNoArg(sp, "getInventory", "method_31548");
                                        setIntField(spInv, safeSlot, "selected", "field_7545");
                                        boolean keepSpModMain = fabricMainEmpty && spInv != null && holdsNonVanillaModStack(itemReg, spInv, safeSlot);
                                        Object spMain = keepSpModMain ? null : buildItemStack(itemReg, rlClass, stackClass, mainItemId, mainCount);
                                        Object spOff = buildItemStack(itemReg, rlClass, stackClass, offItemId, offCount);
                                        if (spMain != null) invokeTwoArgs(sp, mainHand, spMain, "setItemInHand", "method_6122");
                                        if (spOff != null) invokeTwoArgs(sp, offHand, spOff, "setItemInHand", "method_6122");
                                        if (spInv != null && hbSnapshot != null && !hbSnapshot.isEmpty()) {
                                            String[] parts = hbSnapshot.split(",");
                                            for (int i = 0; i < Math.min(9, parts.length); i++) {
                                                int hash = parts[i].indexOf('#');
                                                if (hash <= 0) continue;
                                                String hid = parts[i].substring(0, hash);
                                                int hc = 0;
                                                try { hc = Integer.parseInt(parts[i].substring(hash + 1)); } catch (NumberFormatException ignored) {}
                                                if ((hc <= 0 || "minecraft:air".equals(hid)) && holdsNonVanillaModStack(itemReg, spInv, i)) {
                                                    continue;
                                                }
                                                Object hStack = buildItemStack(itemReg, rlClass, stackClass, hid, hc);
                                                if (hStack != null) {
                                                    invokeMethod(spInv, "setItem", new Class<?>[]{int.class, stackClass}, new Object[]{i, hStack});
                                                }
                                            }
                                        }
                                    }
                                }
                            } catch (Throwable ignored) {
                            }
                        };
                        invokeOneArg(server, serverTask, "execute", "method_18854");
                    }
                } catch (Throwable ignored) {
                }
            };
            invokeOneArg(mc, task, "execute", "method_40000");
        } catch (Throwable ignored) {
        }
    }

    private static boolean holdsNonVanillaModStack(Object itemReg, Object inv, int slot) {
        if (itemReg == null || inv == null) return false;
        Object st = invokeMethod(inv, "getItem", new Class<?>[]{int.class}, new Object[]{slot});
        if (st == null) st = invokeMethod(inv, "method_5438", new Class<?>[]{int.class}, new Object[]{slot});
        if (st == null) return false;
        int cnt = resolveStackCount(st);
        if (cnt <= 0) return false;
        String id = resolveStackItemId(itemReg, st);
        return ModBlockProxyHelper.isNonVanillaId(id);
    }

    private static void setIntField(Object target, int value, String... names) {
        if (target == null) return;
        Class<?> cls = target.getClass();
        while (cls != null && cls != Object.class) {
            ensureModuleAccess(cls);
            for (String name : names) {
                try {
                    java.lang.reflect.Field f = cls.getDeclaredField(name);
                    f.setAccessible(true);
                    f.setInt(target, value);
                    return;
                } catch (Throwable ignored) {
                }
            }
            cls = cls.getSuperclass();
        }
    }

    static Object buildItemStack(Object itemReg, Class<?> rlClass, Class<?> stackClass, String itemId, int count) {
        try {
            if (itemId == null || itemId.isEmpty() || "minecraft:air".equals(itemId) || count <= 0) {
                return getStaticField(stackClass, "EMPTY", "field_8037");
            }
            Object rl = null;
            try {
                java.lang.reflect.Method tryParse = rlClass.getMethod("tryParse", String.class);
                rl = tryParse.invoke(null, itemId);
            } catch (Throwable ignored) {
            }
            if (rl == null) return null;

            Object item = invokeOneArg(itemReg, rl, "getValue", "get", "method_10223");
            if (item instanceof java.util.Optional<?> opt) {
                item = opt.orElse(null);
            }
            if (item != null && item.getClass().getName().contains("Holder")) {
                item = invokeNoArg(item, "value", "comp_349");
            }
            if (item == null) return null;

            int safeCount = Math.max(1, Math.min(64, count));
            for (java.lang.reflect.Constructor<?> ctor : stackClass.getConstructors()) {
                Class<?>[] params = ctor.getParameterTypes();
                if (params.length == 2 && params[0].isInstance(item) && params[1] == int.class) {
                    return ctor.newInstance(item, safeCount);
                }
            }
            for (java.lang.reflect.Constructor<?> ctor : stackClass.getConstructors()) {
                Class<?>[] params = ctor.getParameterTypes();
                if (params.length == 1 && params[0].isInstance(item)) {
                    return ctor.newInstance(item);
                }
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    static Object invokeTwoArgs(Object target, Object arg1, Object arg2, String... names) {
        if (target == null || arg1 == null || arg2 == null) return null;
        ensureModuleAccess(target.getClass());
        for (String name : names) {
            try {
                for (java.lang.reflect.Method m : target.getClass().getMethods()) {
                    if (m.getName().equals(name)
                        && m.getParameterCount() == 2
                        && m.getParameterTypes()[0].isInstance(arg1)
                        && m.getParameterTypes()[1].isInstance(arg2)) {
                        ensureModuleAccess(m.getDeclaringClass());
                        m.setAccessible(true);
                        return m.invoke(target, arg1, arg2);
                    }
                }
            } catch (Throwable ignored) {
            }
        }
        return null;
    }

    private static void sampleAndSendFabricCreateMechanical(SocketChannel ch) {
        if (ch == null) return;
        try {
            Class<?> kbeClass = findLoadedClass(
                "com.simibubi.create.content.kinetics.base.KineticBlockEntity",
                "com.simibubi.create.content.kinetics.base.KineticBlockEntity"
            );
            boolean createPresentNow = kbeClass != null;
            if (createProbeLast == null || createProbeLast.booleanValue() != createPresentNow) {
                createProbeLast = Boolean.valueOf(createPresentNow);
                createProbeReported = true;
                String probe = String.format(
                    "{\"type\":\"mechanical_probe\",\"broadcast\":true,\"loader\":\"%s\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"create_runtime_present\":%s}\n",
                    escapeJson(activeLoader), escapeJson(activeSessionId), activeEpoch, createPresentNow
                );
                writeLine(ch, probe);
                agentLog("[CombinerBusAgent][" + activeLoader + "] Create probe create_runtime_present=" + createPresentNow);
            }
            if (kbeClass == null) {
                return;
            }

            if (!fabricMechSampling.compareAndSet(false, true)) {
                return;
            }
            Class<?> mcClass = findLoadedClass("net.minecraft.client.Minecraft", "net.minecraft.class_310");
            if (mcClass == null) {
                fabricMechSampling.set(false);
                return;
            }
            Object mc = invokeStaticNoArg(mcClass, "getInstance", "method_1551");
            if (mc == null) {
                fabricMechSampling.set(false);
                return;
            }
            Runnable task = () -> {
                try {
                    Object player = getFieldValue(mc, "player", "field_1724");
                    Object level = getFieldValue(mc, "level", "field_1687");
                    if (player == null || level == null) return;

                    Object origin = invokeNoArg(player, "blockPosition", "method_24515");
                    if (origin == null) return;
                    int px = toInt(invokeNoArg(origin, "getX", "method_10263"));
                    int py = toInt(invokeNoArg(origin, "getY", "method_10264"));
                    int pz = toInt(invokeNoArg(origin, "getZ", "method_10260"));
                    java.lang.reflect.Constructor<?> bpCtor = getCachedBlockPosCtor(origin);
                    if (bpCtor == null) return;
                    Class<?> regClass = findLoadedClass("net.minecraft.core.registries.BuiltInRegistries", "net.minecraft.class_7923");
                    Object blockReg = getCachedBlockReg(regClass);

                    int found = 0;
                    for (int dx = -6; dx <= 6 && found < 8; dx++) {
                        for (int dy = -3; dy <= 3 && found < 8; dy++) {
                            for (int dz = -6; dz <= 6 && found < 8; dz++) {
                                Object pos = bpCtor.newInstance(px + dx, py + dy, pz + dz);
                                Object be = invokeOneArg(level, pos, "getBlockEntity", "method_8321");
                                if (be != null && kbeClass.isInstance(be)) {
                                    found++;
                                    String kBlockId = "create:kinetic";
                                    if (blockReg != null) {
                                        Object bstate = invokeNoArg(be, "getBlockState", "method_11010");
                                        Object bobj = bstate != null ? getBlockFast(bstate) : null;
                                        if (bobj != null) {
                                            kBlockId = resolveRegistryKeyFast(blockReg, bobj, "create:kinetic");
                                        }
                                    }
                                    float rpm = toFloat(invokeNoArg(be, "getSpeed", "getSpeed"));
                                    float stress = toFloat(invokeNoArg(be, "calculateStressApplied", "calculateStressApplied"));
                                    float capacity = toFloat(invokeNoArg(be, "calculateAddedStressCapacity", "calculateAddedStressCapacity"));
                                    boolean overstressed = Boolean.TRUE.equals(invokeNoArg(be, "isOverStressed", "isOverStressed"));
                                    String sid = "create@" + (px + dx) + "," + (py + dy) + "," + (pz + dz);
                                    long seq = mechanicalSeq.incrementAndGet();
                                    String msg = String.format(java.util.Locale.ROOT,
                                        "{\"type\":\"mechanical_state\",\"broadcast\":true,\"loader\":\"%s\",\"session_id\":\"%s\",\"authority_epoch\":%d,\"structure_id\":\"%s\",\"block_id\":\"%s\",\"rpm\":%.2f,\"stress_su\":%.2f,\"capacity_su\":%.2f,\"overstressed\":%s,\"seq\":%d}\n",
                                        escapeJson(activeLoader), escapeJson(activeSessionId), activeEpoch, escapeJson(sid), escapeJson(kBlockId), rpm, stress, capacity, overstressed, seq
                                    );
                                    writeLine(ch, msg);
                                }
                            }
                        }
                    }
                } catch (Throwable ignored) {
                } finally {
                    fabricMechSampling.set(false);
                }
            };
            Object dispatched = invokeOneArg(mc, task, "execute", "method_40000");
            if (dispatched == null) {
                fabricMechSampling.set(false);
            }
        } catch (Throwable ignored) {
            fabricMechSampling.set(false);
        }
    }
}
