package com.jvmcombiner.agent;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.Map;
import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;

/**
 * P2-1 / P2-2 / P2-3 / P2-13: Shared Rust/Java MechanicalCommand schema & FNV-1a test tag verifier.
 * NOTE: authMode = "fnv1a_test_non_cryptographic" (NOT cryptographic MAC; real execution stays gated off).
 */
public final class MechanicalCommand {
    public static final int COMMAND_SCHEMA_VERSION = 1;
    public static final int MAX_ID_LEN = 128;
    public static final int MAX_TARGET_RPM = 256;
    public static final String AUTH_MODE_LABEL = "fnv1a_test_non_cryptographic";
    public static final String HMAC_AUTH_MODE_LABEL = "hmac_sha256_v1";
    private static final long FNV_OFFSET = 0xcbf29ce484222325L;
    private static final long FNV_PRIME = 0x00000100000001b3L;

    public final int schemaVersion;
    public final String transactionId;
    public final String clientLoader;
    public final String sessionId;
    public final long worldEpoch;
    public final long clientSeq;
    public final String targetStructureId;
    public final long expectedStructureVersion;
    public final String targetEntityId;
    public final long expectedNodeVersion;
    public final String kind;
    public final String arg;
    public final long issuedAtMs;
    public final long ttlMs;
    public final long authTag;
    public final String hmacHex;
    public final long authorityEpoch;

    public MechanicalCommand(
        int schemaVersion,
        String transactionId,
        String clientLoader,
        String sessionId,
        long worldEpoch,
        long clientSeq,
        String targetStructureId,
        long expectedStructureVersion,
        String targetEntityId,
        long expectedNodeVersion,
        String kind,
        String arg,
        long issuedAtMs,
        long ttlMs,
        long authTag
    ) {
        this(schemaVersion, transactionId, clientLoader, sessionId, worldEpoch, clientSeq,
            targetStructureId, expectedStructureVersion, targetEntityId, expectedNodeVersion,
            kind, arg, issuedAtMs, ttlMs, authTag, "", 0L);
    }

    public MechanicalCommand(
        int schemaVersion,
        String transactionId,
        String clientLoader,
        String sessionId,
        long worldEpoch,
        long clientSeq,
        String targetStructureId,
        long expectedStructureVersion,
        String targetEntityId,
        long expectedNodeVersion,
        String kind,
        String arg,
        long issuedAtMs,
        long ttlMs,
        long authTag,
        String hmacHex,
        long authorityEpoch
    ) {
        this.schemaVersion = schemaVersion;
        this.transactionId = transactionId;
        this.clientLoader = clientLoader;
        this.sessionId = sessionId;
        this.worldEpoch = worldEpoch;
        this.clientSeq = clientSeq;
        this.targetStructureId = targetStructureId;
        this.expectedStructureVersion = expectedStructureVersion;
        this.targetEntityId = targetEntityId;
        this.expectedNodeVersion = expectedNodeVersion;
        this.kind = kind;
        this.arg = arg;
        this.issuedAtMs = issuedAtMs;
        this.ttlMs = ttlMs;
        this.authTag = authTag;
        this.hmacHex = hmacHex != null ? hmacHex : "";
        this.authorityEpoch = authorityEpoch;
    }

    public static MechanicalCommand fromMap(Map<String, String> msg) {
        return new MechanicalCommand(
            parseInt(msg.get("schema_version"), COMMAND_SCHEMA_VERSION),
            msg.getOrDefault("transaction_id", ""),
            msg.getOrDefault("client_loader", msg.getOrDefault("loader", "")),
            msg.getOrDefault("session_id", ""),
            parseLong(msg.get("world_epoch"), 0L),
            parseLong(msg.get("client_seq"), 0L),
            msg.getOrDefault("target_structure_id", ""),
            parseLong(msg.get("expected_structure_version"), 0L),
            msg.getOrDefault("target_entity_id", ""),
            parseLong(msg.get("expected_node_version"), 0L),
            msg.getOrDefault("cmd_kind", ""),
            msg.getOrDefault("cmd_arg", ""),
            parseLong(msg.get("issued_at_ms"), 0L),
            parseLong(msg.get("ttl_ms"), 0L),
            parseLongUnsigned(msg.get("auth_tag"), 0L),
            msg.getOrDefault("hmac_hex", ""),
            parseLong(msg.get("authority_epoch"), 0L)
        );
    }

    public String canonicalWireString(long effectiveAuthorityEpoch) {
        return schemaVersion + "|" + transactionId + "|" + clientLoader + "|" + sessionId + "|"
            + effectiveAuthorityEpoch + "|" + worldEpoch + "|" + clientSeq + "|" + targetStructureId + "|"
            + expectedStructureVersion + "|" + targetEntityId + "|" + expectedNodeVersion + "|"
            + kind + "|" + arg + "|" + issuedAtMs + "|" + ttlMs;
    }

    public boolean verifyHmacSha256(byte[] sessionKeyBytes, long effectiveAuthorityEpoch) {
        if (sessionKeyBytes == null || sessionKeyBytes.length == 0 || hmacHex == null || hmacHex.length() != 64) {
            return false;
        }
        try {
            Mac mac = Mac.getInstance("HmacSHA256");
            mac.init(new SecretKeySpec(sessionKeyBytes, "HmacSHA256"));
            byte[] computed = mac.doFinal(canonicalWireString(effectiveAuthorityEpoch).getBytes(StandardCharsets.UTF_8));
            byte[] provided = hexToBytes(hmacHex);
            return provided != null && MessageDigest.isEqual(computed, provided);
        } catch (Exception e) {
            return false;
        }
    }

    public static byte[] hexToBytes(String hex) {
        if (hex == null || (hex.length() % 2) != 0) return null;
        int len = hex.length() / 2;
        byte[] out = new byte[len];
        for (int i = 0; i < len; i++) {
            int hi = Character.digit(hex.charAt(i * 2), 16);
            int lo = Character.digit(hex.charAt(i * 2 + 1), 16);
            if (hi < 0 || lo < 0) return null;
            out[i] = (byte) ((hi << 4) | lo);
        }
        return out;
    }

    public String validateSchema() {
        if (schemaVersion != COMMAND_SCHEMA_VERSION) {
            return "BadSchema:schema_version";
        }
        String[] ids = {transactionId, sessionId, targetStructureId, targetEntityId};
        String[] names = {"transaction_id", "session_id", "target_structure_id", "target_entity_id"};
        for (int i = 0; i < ids.length; i++) {
            String v = ids[i];
            if (v == null || v.isEmpty() || v.length() > MAX_ID_LEN || hasBadChar(v)) {
                return "BadSchema:" + names[i];
            }
        }
        if (ttlMs <= 0 || clientSeq <= 0) {
            return "BadSchema:ttl_or_seq";
        }
        switch (kind) {
            case "trigger_press", "toggle_clutch" -> {}
            case "insert_item" -> {
                if (arg == null || arg.isEmpty() || arg.length() > MAX_ID_LEN || !arg.contains(":") || hasBadChar(arg)) {
                    return "BadSchema:item_id";
                }
            }
            case "set_target_rpm" -> {
                int rpm = parseInt(arg, -1);
                if (rpm < 0 || rpm > MAX_TARGET_RPM) {
                    return "BadSchema:rpm";
                }
            }
            default -> {
                return "BadSchema:kind";
            }
        }
        return null;
    }

    public long computeTag(long sessionKey) {
        long h = FNV_OFFSET;
        for (int i = 0; i < 8; i++) {
            h ^= (sessionKey >>> (i * 8)) & 0xffL;
            h *= FNV_PRIME;
        }
        String canon = schemaVersion + "|" + transactionId + "|" + clientLoader + "|" + sessionId + "|"
            + worldEpoch + "|" + clientSeq + "|" + targetStructureId + "|" + expectedStructureVersion + "|"
            + targetEntityId + "|" + expectedNodeVersion + "|" + kind + "|" + arg + "|"
            + issuedAtMs + "|" + ttlMs;
        byte[] bytes = canon.getBytes(StandardCharsets.UTF_8);
        for (byte b : bytes) {
            h ^= (b & 0xffL);
            h *= FNV_PRIME;
        }
        return h;
    }

    private static boolean hasBadChar(String s) {
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (Character.isISOControl(c) || c == '|') {
                return true;
            }
        }
        return false;
    }

    private static int parseInt(String s, int def) {
        if (s == null || s.isBlank()) return def;
        try { return Integer.parseInt(s.trim()); } catch (NumberFormatException e) { return def; }
    }

    private static long parseLong(String s, long def) {
        if (s == null || s.isBlank()) return def;
        try { return Long.parseLong(s.trim()); } catch (NumberFormatException e) { return def; }
    }

    private static long parseLongUnsigned(String s, long def) {
        if (s == null || s.isBlank()) return def;
        try { return Long.parseUnsignedLong(s.trim()); } catch (NumberFormatException e) { return def; }
    }
}
