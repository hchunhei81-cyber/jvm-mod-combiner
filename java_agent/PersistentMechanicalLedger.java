package com.jvmcombiner.agent;

import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.channels.FileLock;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.nio.file.StandardOpenOption;
import java.nio.file.attribute.PosixFilePermissions;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import java.util.concurrent.locks.ReentrantLock;
import java.util.zip.CRC32;

/**
 * P2-4..P2-10: Persistent WAL + Watermark Mechanical Ledger for Fabric Authority.
 *
 * Guarantees:
 * - Bounded per-client result map + monotonic eviction watermark (`ResultEvicted` for seq <= watermark).
 * - `(clientLoader, clientSeq)` bound to a single `transactionId` (`TransactionIdConflict`).
 * - Two-phase WAL (`PREPARE` -> side effect -> `COMMIT`) with `fsync`.
 *   Uncommitted `PREPARE` recovers as `Indeterminate` (NEVER blindly re-executed).
 * - Corrupted, truncated, or incompatible-version WAL fails closed (`LedgerCorruptionException`).
 * - Authority epoch increments on Fabric recovery; old-session retries are strictly rejected.
 */
public final class PersistentMechanicalLedger implements AutoCloseable {
    public static final int LEDGER_FORMAT_VERSION = 1;
    public static final String WAL_PREFIX = "V1";

    public static final class LedgerCorruptionException extends IOException {
        public LedgerCorruptionException(String msg) {
            super(msg);
        }
    }

    public static final class NodeState {
        public final String structureId;
        public long structureVersion;
        public final String entityId;
        public long nodeVersion;
        public int progressPct;
        public int rpm;
        public boolean powered;
        public String recipeId;
        public final int capacitySu;
        public final int impactPerRpm;

        public NodeState(
            String structureId,
            long structureVersion,
            String entityId,
            long nodeVersion,
            int progressPct,
            int rpm,
            boolean powered,
            String recipeId,
            int capacitySu,
            int impactPerRpm
        ) {
            this.structureId = structureId;
            this.structureVersion = structureVersion;
            this.entityId = entityId;
            this.nodeVersion = nodeVersion;
            this.progressPct = progressPct;
            this.rpm = rpm;
            this.powered = powered;
            this.recipeId = recipeId;
            this.capacitySu = capacitySu;
            this.impactPerRpm = impactPerRpm;
        }
    }

    public static final class LedgerOutcome {
        public final String transactionId;
        public final String status; // Applied, Indeterminate, Rejected:...
        public final long structureVersion;
        public final long nodeVersion;
        public final int progressPct;
        public final int rpm;

        public LedgerOutcome(
            String transactionId,
            String status,
            long structureVersion,
            long nodeVersion,
            int progressPct,
            int rpm
        ) {
            this.transactionId = transactionId;
            this.status = status;
            this.structureVersion = structureVersion;
            this.nodeVersion = nodeVersion;
            this.progressPct = progressPct;
            this.rpm = rpm;
        }
    }

    public static final class ExecResponse {
        public final String status;
        public final boolean replayed;
        public final long structureVersion;
        public final long nodeVersion;
        public final int progressPct;
        public final int rpm;
        public final long watermark;
        public final long authorityEpoch;

        public ExecResponse(
            String status,
            boolean replayed,
            long structureVersion,
            long nodeVersion,
            int progressPct,
            int rpm,
            long watermark,
            long authorityEpoch
        ) {
            this.status = status;
            this.replayed = replayed;
            this.structureVersion = structureVersion;
            this.nodeVersion = nodeVersion;
            this.progressPct = progressPct;
            this.rpm = rpm;
            this.watermark = watermark;
            this.authorityEpoch = authorityEpoch;
        }
    }

    private static final class ClientLedger {
        long watermark = 0;
        final TreeMap<Long, LedgerOutcome> outcomes = new TreeMap<>();
    }

    private final Path walPath;
    private final Path ckptPath;
    private final int capacity;
    private final FileChannel lockChannel;
    private final FileLock dirLock;
    private final ReentrantLock opLock = new ReentrantLock(true);
    private long authorityEpoch;
    private long worldEpoch;
    private final Map<String, ClientLedger> perClient = new HashMap<>();
    private final Map<String, String> rawCommitPayloads = new HashMap<>();
    private final Map<String, NodeState> nodes = new HashMap<>();
    private final Map<String, Integer> effectCounts = new HashMap<>();
    private long indeterminateCount = 0;
    private long checkpointCount = 0;
    private long walCompactionCount = 0;
    private boolean simulateDiskFull = false;

    private PersistentMechanicalLedger(
        Path walPath,
        Path ckptPath,
        int capacity,
        long authorityEpoch,
        long worldEpoch,
        FileChannel lockChannel,
        FileLock dirLock
    ) {
        this.walPath = walPath;
        this.ckptPath = ckptPath;
        this.capacity = Math.max(1, capacity);
        this.authorityEpoch = authorityEpoch;
        this.worldEpoch = worldEpoch;
        this.lockChannel = lockChannel;
        this.dirLock = dirLock;
    }

    @Override
    public void close() throws IOException {
        opLock.lock();
        try {
            if (dirLock != null && dirLock.isValid()) {
                dirLock.release();
            }
            if (lockChannel != null && lockChannel.isOpen()) {
                lockChannel.close();
            }
        } finally {
            opLock.unlock();
        }
    }

    private static void fsyncDirectory(Path dir) {
        try (FileChannel ch = FileChannel.open(dir, StandardOpenOption.READ)) {
            ch.force(true);
        } catch (IOException ignored) {
            // Best-effort on filesystems that disallow opening directories via FileChannel
        }
    }

    private static void rejectIfSymlink(Path p) throws LedgerCorruptionException {
        if (Files.isSymbolicLink(p)) {
            throw new LedgerCorruptionException("Symlink rejected for ledger security: " + p);
        }
    }

    private static void enforceOwnerOnly0600(Path p) {
        try {
            Files.setPosixFilePermissions(p, PosixFilePermissions.fromString("rw-------"));
        } catch (UnsupportedOperationException | IOException ignored) {
            // Best-effort on non-POSIX filesystems
        }
    }

    public static PersistentMechanicalLedger openAndRecover(
        Path ledgerDir,
        int capacity,
        long defaultWorldEpoch,
        boolean bumpAuthorityEpoch
    ) throws IOException {
        return openAndRecover(ledgerDir, capacity, defaultWorldEpoch, bumpAuthorityEpoch, "");
    }

    public static PersistentMechanicalLedger openAndRecover(
        Path ledgerDir,
        int capacity,
        long defaultWorldEpoch,
        boolean bumpAuthorityEpoch,
        String injectRecoveryCrashStage
    ) throws IOException {
        rejectIfSymlink(ledgerDir);
        Files.createDirectories(ledgerDir);
        if (!Files.isDirectory(ledgerDir, LinkOption.NOFOLLOW_LINKS)) {
            throw new LedgerCorruptionException("Ledger directory is not a regular directory (NOFOLLOW_LINKS): " + ledgerDir);
        }
        Path canonicalDir = ledgerDir.toRealPath(LinkOption.NOFOLLOW_LINKS);
        Path lockFile = canonicalDir.resolve("mechanical_ledger.lock");
        rejectIfSymlink(lockFile);
        FileChannel lockCh = FileChannel.open(lockFile, StandardOpenOption.CREATE, StandardOpenOption.WRITE);
        FileLock lock = lockCh.tryLock();
        if (lock == null) {
            lockCh.close();
            throw new LedgerCorruptionException("Ledger directory already locked by active instance: " + canonicalDir);
        }
        if (!Files.isRegularFile(lockFile, LinkOption.NOFOLLOW_LINKS)) {
            lock.release();
            lockCh.close();
            throw new LedgerCorruptionException("Lock file replaced or non-regular (TOCTOU guard): " + lockFile);
        }
        enforceOwnerOnly0600(lockFile);

        PersistentMechanicalLedger ledger = null;
        try {
            Path wal = canonicalDir.resolve("mechanical_ledger.wal");
            Path ckpt = canonicalDir.resolve("mechanical_ledger.ckpt");
            Path tmpWal = canonicalDir.resolve("mechanical_ledger.wal.tmp");
            Path tmpCkpt = canonicalDir.resolve("mechanical_ledger.ckpt.tmp");
            rejectIfSymlink(wal);
            rejectIfSymlink(ckpt);
            rejectIfSymlink(tmpWal);
            rejectIfSymlink(tmpCkpt);
            if (tmpWal.normalize().startsWith(canonicalDir)) {
                Files.deleteIfExists(tmpWal);
            }
            if (tmpCkpt.normalize().startsWith(canonicalDir)) {
                Files.deleteIfExists(tmpCkpt);
            }

            ledger = new PersistentMechanicalLedger(wal, ckpt, capacity, 1L, defaultWorldEpoch, lockCh, lock);

            if (Files.exists(ckpt)) {
                ledger.replayRecordFile(ckpt);
            }

            if ("during_recovery".equals(injectRecoveryCrashStage)) {
                throw new IOException("INJECTED_CRASH_DURING_RECOVERY");
            }

            if (Files.exists(wal)) {
                ledger.replayRecordFile(wal);
                if (bumpAuthorityEpoch) {
                    ledger.authorityEpoch++;
                    ledger.appendWal("HDR|" + LEDGER_FORMAT_VERSION + "|" + ledger.authorityEpoch + "|" + ledger.worldEpoch);
                }
            } else {
                ledger.appendWal("HDR|" + LEDGER_FORMAT_VERSION + "|" + ledger.authorityEpoch + "|" + ledger.worldEpoch);
            }
            return ledger;
        } catch (Throwable t) {
            if (ledger != null) {
                try { ledger.close(); } catch (IOException ignored) {}
            } else {
                try { if (lock.isValid()) lock.release(); } catch (IOException ignored) {}
                try { lockCh.close(); } catch (IOException ignored) {}
            }
            throw t;
        }
    }

    private void replayRecordFile(Path file) throws IOException {
        List<String> lines = Files.readAllLines(file, StandardCharsets.UTF_8);
        Map<String, String> preparedTx = new HashMap<>();
        for (int i = 0; i < lines.size(); i++) {
            String line = lines.get(i);
            if (line.isEmpty()) continue;
            String[] outer = line.split("\\|", 3);
            if (outer.length != 3 || !WAL_PREFIX.equals(outer[0])) {
                throw new LedgerCorruptionException("Invalid WAL header/version at line " + (i + 1));
            }
            long expectedCrc;
            try {
                expectedCrc = Long.parseUnsignedLong(outer[1], 16);
            } catch (NumberFormatException e) {
                throw new LedgerCorruptionException("Invalid CRC hex at line " + (i + 1));
            }
            if (crc32(outer[2]) != expectedCrc) {
                throw new LedgerCorruptionException("CRC mismatch (corrupted/truncated WAL) at line " + (i + 1));
            }
            String[] parts = outer[2].split("\\|", -1);
            String recType = parts[0];
            switch (recType) {
                case "HDR" -> {
                    if (parts.length < 4) throw new LedgerCorruptionException("Malformed HDR");
                    int fmt = Integer.parseInt(parts[1]);
                    if (fmt != LEDGER_FORMAT_VERSION) {
                        throw new LedgerCorruptionException("Unsupported ledger format version: " + fmt);
                    }
                    this.authorityEpoch = Math.max(this.authorityEpoch, Long.parseLong(parts[2]));
                    this.worldEpoch = Long.parseLong(parts[3]);
                }
                case "WM" -> {
                    if (parts.length < 3) throw new LedgerCorruptionException("Malformed WM");
                    ClientLedger cl = perClient.computeIfAbsent(parts[1], k -> new ClientLedger());
                    cl.watermark = Math.max(cl.watermark, Long.parseLong(parts[2]));
                }
                case "STATE" -> {
                    if (parts.length < 11) throw new LedgerCorruptionException("Malformed STATE");
                    NodeState ns = new NodeState(
                        parts[1], Long.parseLong(parts[2]), parts[3], Long.parseLong(parts[4]),
                        Integer.parseInt(parts[5]), Integer.parseInt(parts[6]),
                        Boolean.parseBoolean(parts[7]), parts[8],
                        Integer.parseInt(parts[9]), Integer.parseInt(parts[10])
                    );
                    String nodeKey = ns.structureId + "/" + ns.entityId;
                    NodeState prevNode = this.nodes.get(nodeKey);
                    if (prevNode == null || ns.nodeVersion >= prevNode.nodeVersion) {
                        this.nodes.put(nodeKey, ns);
                    }
                }
                case "PREPARE" -> {
                    if (parts.length < 6) throw new LedgerCorruptionException("Malformed PREPARE");
                    String key = parts[1] + ":" + parts[2];
                    preparedTx.put(key, parts[3] + "|" + parts[4] + "|" + parts[5]);
                }
                case "COMMIT" -> {
                    if (parts.length < 9) throw new LedgerCorruptionException("Malformed COMMIT");
                    String client = parts[1];
                    long seq = Long.parseLong(parts[2]);
                    String txId = parts[3];
                    String status = parts[4];
                    long sv = Long.parseLong(parts[5]);
                    long nv = Long.parseLong(parts[6]);
                    int prog = Integer.parseInt(parts[7]);
                    int rpm = Integer.parseInt(parts[8]);
                    preparedTx.remove(client + ":" + seq);
                    ClientLedger cl = perClient.computeIfAbsent(client, k -> new ClientLedger());
                    String commitKey = client + ":" + seq;
                    LedgerOutcome already = cl.outcomes.get(seq);
                    String prevRaw = rawCommitPayloads.get(commitKey);
                    if (already != null) {
                        if ((prevRaw != null && !prevRaw.equals(outer[2]))
                            || !already.transactionId.equals(txId)
                            || !already.status.equals(status)
                            || already.structureVersion != sv
                            || already.nodeVersion != nv
                            || already.progressPct != prog
                            || already.rpm != rpm) {
                            throw new LedgerCorruptionException(
                                "WAL payload conflict for " + commitKey + " tx=" + txId
                            );
                        }
                    } else {
                        rawCommitPayloads.put(commitKey, outer[2]);
                        this.recordBounded(client, seq, new LedgerOutcome(txId, status, sv, nv, prog, rpm));
                        if ("Applied".equals(status)) {
                            this.effectCounts.merge(txId, 1, Integer::sum);
                        }
                    }
                }
                default -> throw new LedgerCorruptionException("Unknown WAL record: " + recType);
            }
        }
        // Any PREPARE without COMMIT crashed mid-boundary -> Indeterminate (never re-execute!)
        for (Map.Entry<String, String> e : preparedTx.entrySet()) {
            String[] cs = e.getKey().split(":", 2);
            String[] meta = e.getValue().split("\\|", 3);
            long seq = Long.parseLong(cs[1]);
            this.recordBounded(cs[0], seq, new LedgerOutcome(meta[0], "Indeterminate", 0L, 0L, 0, 0));
            this.indeterminateCount++;
        }
    }

    public synchronized void createCheckpointAndCompact() throws IOException {
        createCheckpointAndCompact("");
    }

    public void createCheckpointAndCompact(String injectCrashStage) throws IOException {
        opLock.lock();
        try {
            if (simulateDiskFull) {
                throw new IOException("Simulated ENOSPC: disk full during checkpoint");
            }
            if (dirLock == null || !dirLock.isValid()) {
                throw new LedgerCorruptionException("Ledger FileLock is no longer valid during checkpoint");
            }
            Path tmpCkpt = ckptPath.resolveSibling("mechanical_ledger.ckpt.tmp");
            rejectIfSymlink(tmpCkpt);
            StringBuilder sb = new StringBuilder();
            sb.append(formatWalLine("HDR|" + LEDGER_FORMAT_VERSION + "|" + authorityEpoch + "|" + worldEpoch));
            for (Map.Entry<String, ClientLedger> e : perClient.entrySet()) {
                sb.append(formatWalLine("WM|" + e.getKey() + "|" + e.getValue().watermark));
                for (Map.Entry<Long, LedgerOutcome> o : e.getValue().outcomes.entrySet()) {
                    LedgerOutcome out = o.getValue();
                    sb.append(formatWalLine(String.format(
                        "COMMIT|%s|%d|%s|%s|%d|%d|%d|%d",
                        e.getKey(), o.getKey(), out.transactionId, out.status,
                        out.structureVersion, out.nodeVersion, out.progressPct, out.rpm
                    )));
                }
            }
            for (NodeState ns : nodes.values()) {
                sb.append(formatWalLine(String.format(
                    "STATE|%s|%d|%s|%d|%d|%d|%s|%s|%d|%d",
                    ns.structureId, ns.structureVersion, ns.entityId, ns.nodeVersion,
                    ns.progressPct, ns.rpm, ns.powered, ns.recipeId, ns.capacitySu, ns.impactPerRpm
                )));
            }
            try (FileChannel ch = FileChannel.open(tmpCkpt, StandardOpenOption.CREATE, StandardOpenOption.WRITE, StandardOpenOption.TRUNCATE_EXISTING)) {
                ByteBuffer buf = ByteBuffer.wrap(sb.toString().getBytes(StandardCharsets.UTF_8));
                while (buf.hasRemaining()) {
                    ch.write(buf);
                }
                ch.force(true);
            }
            enforceOwnerOnly0600(tmpCkpt);
            Files.move(tmpCkpt, ckptPath, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
            fsyncDirectory(ckptPath.getParent());
            checkpointCount++;

            if ("after_ckpt_replace_before_wal_rotate".equals(injectCrashStage)) {
                throw new IOException("INJECTED_CRASH_AFTER_CKPT_BEFORE_WAL_ROTATE");
            }

            // Compact WAL atomically
            Path tmpWal = walPath.resolveSibling("mechanical_ledger.wal.tmp");
            rejectIfSymlink(tmpWal);
            String hdr = formatWalLine("HDR|" + LEDGER_FORMAT_VERSION + "|" + authorityEpoch + "|" + worldEpoch);
            try (FileChannel ch = FileChannel.open(tmpWal, StandardOpenOption.CREATE, StandardOpenOption.WRITE, StandardOpenOption.TRUNCATE_EXISTING)) {
                ByteBuffer buf = ByteBuffer.wrap(hdr.getBytes(StandardCharsets.UTF_8));
                while (buf.hasRemaining()) {
                    ch.write(buf);
                }
                ch.force(true);
            }
            enforceOwnerOnly0600(tmpWal);
            Files.move(tmpWal, walPath, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
            fsyncDirectory(walPath.getParent());
            walCompactionCount++;

            if ("after_wal_rotate".equals(injectCrashStage)) {
                throw new IOException("INJECTED_CRASH_AFTER_WAL_ROTATE");
            }
        } finally {
            opLock.unlock();
        }
    }

    public synchronized void setSimulateDiskFull(boolean simulateDiskFull) {
        this.simulateDiskFull = simulateDiskFull;
    }

    public synchronized long getCheckpointCount() {
        return checkpointCount;
    }

    public synchronized long getWalCompactionCount() {
        return walCompactionCount;
    }

    public synchronized ExecResponse executeWithHmac(
        MechanicalCommand cmd,
        String activeSessionId,
        byte[] hmacKeyBytes,
        long nowMs,
        String injectCrashStage
    ) throws IOException {
        String schemaErr = cmd.validateSchema();
        if (schemaErr != null) {
            return errResp(schemaErr, 0, 0, cmd.clientLoader);
        }
        if ("forge".equals(cmd.clientLoader) || (!"fabric".equals(cmd.clientLoader) && !"neoforge".equals(cmd.clientLoader))) {
            return errResp("UnauthorizedLoader:" + cmd.clientLoader, 0, 0, cmd.clientLoader);
        }
        if (cmd.authorityEpoch != authorityEpoch || !activeSessionId.equals(cmd.sessionId)) {
            return errResp("StaleSession", 0, 0, cmd.clientLoader);
        }
        if (!cmd.verifyHmacSha256(hmacKeyBytes, authorityEpoch)) {
            return errResp("AuthFailed", 0, 0, cmd.clientLoader);
        }
        return execute(cmd, activeSessionId, 0L, nowMs, injectCrashStage, true);
    }

    public void registerNode(NodeState ns) throws IOException {
        opLock.lock();
        try {
            nodes.put(ns.structureId + "/" + ns.entityId, ns);
            appendState(ns);
        } finally {
            opLock.unlock();
        }
    }

    public ExecResponse execute(
        MechanicalCommand cmd,
        String activeSessionId,
        long sessionKey,
        long nowMs,
        String injectCrashStage
    ) throws IOException {
        return execute(cmd, activeSessionId, sessionKey, nowMs, injectCrashStage, false);
    }

    private ExecResponse execute(
        MechanicalCommand cmd,
        String activeSessionId,
        long sessionKey,
        long nowMs,
        String injectCrashStage,
        boolean skipFnvTagCheck
    ) throws IOException {
        opLock.lock();
        try {
            return executeLocked(cmd, activeSessionId, sessionKey, nowMs, injectCrashStage, skipFnvTagCheck);
        } finally {
            opLock.unlock();
        }
    }

    private ExecResponse executeLocked(
        MechanicalCommand cmd,
        String activeSessionId,
        long sessionKey,
        long nowMs,
        String injectCrashStage,
        boolean skipFnvTagCheck
    ) throws IOException {
        String schemaErr = cmd.validateSchema();
        if (schemaErr != null) {
            return errResp(schemaErr, 0, 0, cmd.clientLoader);
        }
        if ("forge".equals(cmd.clientLoader) || (!"fabric".equals(cmd.clientLoader) && !"neoforge".equals(cmd.clientLoader))) {
            return errResp("UnauthorizedLoader:" + cmd.clientLoader, 0, 0, cmd.clientLoader);
        }
        if (!activeSessionId.equals(cmd.sessionId)) {
            return errResp("StaleSession", 0, 0, cmd.clientLoader);
        }
        if (!skipFnvTagCheck && cmd.authTag != cmd.computeTag(sessionKey)) {
            return errResp("AuthFailed", 0, 0, cmd.clientLoader);
        }
        if (cmd.worldEpoch != worldEpoch) {
            return errResp("StaleWorldEpoch", 0, 0, cmd.clientLoader);
        }
        if (nowMs > cmd.issuedAtMs + cmd.ttlMs) {
            return errResp("Expired", 0, 0, cmd.clientLoader);
        }

        ClientLedger cl = perClient.computeIfAbsent(cmd.clientLoader, k -> new ClientLedger());
        LedgerOutcome existing = cl.outcomes.get(cmd.clientSeq);
        if (existing != null) {
            if (!existing.transactionId.equals(cmd.transactionId)) {
                return errResp("TransactionIdConflict", existing.structureVersion, existing.nodeVersion, cmd.clientLoader);
            }
            if ("Indeterminate".equals(existing.status)) {
                return new ExecResponse("Indeterminate", true, existing.structureVersion, existing.nodeVersion, existing.progressPct, existing.rpm, cl.watermark, authorityEpoch);
            }
            return new ExecResponse(existing.status, true, existing.structureVersion, existing.nodeVersion, existing.progressPct, existing.rpm, cl.watermark, authorityEpoch);
        }
        if (cmd.clientSeq <= cl.watermark) {
            return new ExecResponse("ResultEvicted", false, 0, 0, 0, 0, cl.watermark, authorityEpoch);
        }

        NodeState ns = nodes.get(cmd.targetStructureId + "/" + cmd.targetEntityId);
        if (ns == null) {
            return errResp("UnknownStructureOrEntity", 0, 0, cmd.clientLoader);
        }
        if (ns.structureVersion != cmd.expectedStructureVersion) {
            return errResp("StaleStructureVersion", ns.structureVersion, ns.nodeVersion, cmd.clientLoader);
        }
        if (ns.nodeVersion != cmd.expectedNodeVersion) {
            return errResp("StaleNodeVersion", ns.structureVersion, ns.nodeVersion, cmd.clientLoader);
        }

        // Phase 1: Durable PREPARE record before any mechanical side effect
        appendWal(String.format(
            "PREPARE|%s|%d|%s|%s|%s",
            cmd.clientLoader, cmd.clientSeq, cmd.transactionId, cmd.targetStructureId, cmd.targetEntityId
        ));
        if ("after_prepare_before_commit".equals(injectCrashStage)) {
            return new ExecResponse("CrashSimulatedAfterPrepare", false, ns.structureVersion, ns.nodeVersion, ns.progressPct, ns.rpm, cl.watermark, authorityEpoch);
        }

        // Phase 2: Apply side effect
        int nextRpm = ns.rpm;
        if ("set_target_rpm".equals(cmd.kind)) {
            nextRpm = Integer.parseInt(cmd.arg.trim());
        }
        long predictedSu = (long) nextRpm * ns.impactPerRpm;
        if (predictedSu > ns.capacitySu) {
            LedgerOutcome overload = new LedgerOutcome(cmd.transactionId, "RejectedStressOverload", ns.structureVersion, ns.nodeVersion, ns.progressPct, ns.rpm);
            String overloadCommit = String.format(
                "COMMIT|%s|%d|%s|%s|%d|%d|%d|%d",
                cmd.clientLoader, cmd.clientSeq, cmd.transactionId, overload.status, overload.structureVersion, overload.nodeVersion, overload.progressPct, overload.rpm
            );
            rawCommitPayloads.put(cmd.clientLoader + ":" + cmd.clientSeq, overloadCommit);
            recordBounded(cmd.clientLoader, cmd.clientSeq, overload);
            appendWal(overloadCommit);
            return new ExecResponse(overload.status, false, overload.structureVersion, overload.nodeVersion, overload.progressPct, overload.rpm, cl.watermark, authorityEpoch);
        }

        if ("trigger_press".equals(cmd.kind)) {
            ns.progressPct = Math.min(100, ns.progressPct + 50);
        } else if ("insert_item".equals(cmd.kind)) {
            ns.recipeId = cmd.arg;
            ns.progressPct = 0;
        } else if ("toggle_clutch".equals(cmd.kind)) {
            ns.powered = !ns.powered;
        } else if ("set_target_rpm".equals(cmd.kind)) {
            ns.rpm = nextRpm;
        }
        ns.nodeVersion += 1;
        effectCounts.merge(cmd.transactionId, 1, Integer::sum);

        // Phase 3: Persist updated node state + COMMIT record
        appendState(ns);
        LedgerOutcome applied = new LedgerOutcome(cmd.transactionId, "Applied", ns.structureVersion, ns.nodeVersion, ns.progressPct, ns.rpm);
        String appliedCommit = String.format(
            "COMMIT|%s|%d|%s|Applied|%d|%d|%d|%d",
            cmd.clientLoader, cmd.clientSeq, cmd.transactionId, applied.structureVersion, applied.nodeVersion, applied.progressPct, applied.rpm
        );
        rawCommitPayloads.put(cmd.clientLoader + ":" + cmd.clientSeq, appliedCommit);
        recordBounded(cmd.clientLoader, cmd.clientSeq, applied);
        appendWal(appliedCommit);

        if ("after_commit_before_ack".equals(injectCrashStage)) {
            return new ExecResponse("CrashSimulatedAfterCommitBeforeAck", false, applied.structureVersion, applied.nodeVersion, applied.progressPct, applied.rpm, cl.watermark, authorityEpoch);
        }
        return new ExecResponse("Applied", false, applied.structureVersion, applied.nodeVersion, applied.progressPct, applied.rpm, cl.watermark, authorityEpoch);
    }

    public synchronized ExecResponse query(String clientLoader, long clientSeq) {
        ClientLedger cl = perClient.get(clientLoader);
        if (cl == null) {
            return new ExecResponse("New", false, 0, 0, 0, 0, 0, authorityEpoch);
        }
        LedgerOutcome out = cl.outcomes.get(clientSeq);
        if (out != null) {
            return new ExecResponse(out.status, true, out.structureVersion, out.nodeVersion, out.progressPct, out.rpm, cl.watermark, authorityEpoch);
        }
        if (clientSeq <= cl.watermark) {
            return new ExecResponse("ResultEvicted", false, 0, 0, 0, 0, cl.watermark, authorityEpoch);
        }
        return new ExecResponse("New", false, 0, 0, 0, 0, cl.watermark, authorityEpoch);
    }

    public synchronized long getWatermark(String clientLoader) {
        ClientLedger cl = perClient.get(clientLoader);
        return cl != null ? cl.watermark : 0L;
    }

    public synchronized long getAuthorityEpoch() {
        return authorityEpoch;
    }

    public synchronized long getIndeterminateCount() {
        return indeterminateCount;
    }

    public synchronized int getEffectCount(String txId) {
        return effectCounts.getOrDefault(txId, 0);
    }

    public int getRawPayloadIndexSize() {
        opLock.lock();
        try {
            return rawCommitPayloads.size();
        } finally {
            opLock.unlock();
        }
    }

    public boolean verifyIndexWatermarkConsistency() {
        opLock.lock();
        try {
            int totalOutcomes = 0;
            for (Map.Entry<String, ClientLedger> e : perClient.entrySet()) {
                ClientLedger cl = e.getValue();
                if (cl.outcomes.size() > capacity) {
                    return false;
                }
                for (Long seq : cl.outcomes.keySet()) {
                    if (seq <= cl.watermark) {
                        return false;
                    }
                    if (!rawCommitPayloads.containsKey(e.getKey() + ":" + seq)) {
                        return false;
                    }
                }
                totalOutcomes += cl.outcomes.size();
            }
            return rawCommitPayloads.size() == totalOutcomes;
        } finally {
            opLock.unlock();
        }
    }

    public synchronized NodeState getNode(String structureId, String entityId) {
        return nodes.get(structureId + "/" + entityId);
    }

    private ExecResponse errResp(String status, long sv, long nv, String clientLoader) {
        return new ExecResponse(status, false, sv, nv, 0, 0, getWatermark(clientLoader), authorityEpoch);
    }

    private void recordBounded(String clientLoader, long seq, LedgerOutcome outcome) {
        ClientLedger cl = perClient.computeIfAbsent(clientLoader, k -> new ClientLedger());
        cl.outcomes.put(seq, outcome);
        while (cl.outcomes.size() > capacity) {
            Long oldest = cl.outcomes.firstKey();
            cl.outcomes.remove(oldest);
            rawCommitPayloads.remove(clientLoader + ":" + oldest);
            cl.watermark = Math.max(cl.watermark, oldest);
        }
    }

    private void appendState(NodeState ns) throws IOException {
        appendWal(String.format(
            "STATE|%s|%d|%s|%d|%d|%d|%s|%s|%d|%d",
            ns.structureId, ns.structureVersion, ns.entityId, ns.nodeVersion,
            ns.progressPct, ns.rpm, ns.powered, ns.recipeId, ns.capacitySu, ns.impactPerRpm
        ));
    }

    private static String formatWalLine(String payload) {
        return WAL_PREFIX + "|" + Long.toHexString(crc32(payload)) + "|" + payload + "\n";
    }

    private void appendWal(String payload) throws IOException {
        if (simulateDiskFull) {
            throw new IOException("Simulated ENOSPC: disk full");
        }
        String line = formatWalLine(payload);
        try (FileChannel ch = FileChannel.open(walPath, StandardOpenOption.CREATE, StandardOpenOption.WRITE, StandardOpenOption.APPEND)) {
            ByteBuffer buf = ByteBuffer.wrap(line.getBytes(StandardCharsets.UTF_8));
            while (buf.hasRemaining()) {
                ch.write(buf);
            }
            ch.force(true);
        }
        enforceOwnerOnly0600(walPath);
    }

    private static long crc32(String s) {
        CRC32 crc = new CRC32();
        crc.update(s.getBytes(StandardCharsets.UTF_8));
        return crc.getValue();
    }
}
