package com.jvmcombiner.agent;

import java.util.Iterator;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicLong;

/**
 * K-5..K-15: Real-world entity lifecycle manager for Fabric authority and
 * NeoForge read-only mirror registries.
 * Enforces that NeoForge mirror entities NEVER participate in authoritative simulation.
 */
public final class WorldEntityLifecycle {
    public static final class MirrorEntity {
        public final String entityId;
        public final String entityType;
        public final String dimension;
        public final int hp;
        public final int maxHp;
        public final long lastSeq;
        public final boolean mirrorOnly = true;

        public MirrorEntity(
            String entityId,
            String entityType,
            String dimension,
            int hp,
            int maxHp,
            long lastSeq
        ) {
            this.entityId = entityId;
            this.entityType = entityType;
            this.dimension = dimension;
            this.hp = hp;
            this.maxHp = maxHp;
            this.lastSeq = lastSeq;
        }
    }

    private final Map<String, MirrorEntity> mirrorEntities = new ConcurrentHashMap<>();
    private final AtomicLong mirrorSimulationBlocked = new AtomicLong(0);
    private boolean playerAlive = true;
    private int playerHp = 20;
    private String playerDimension = "minecraft:overworld";

    public void applyMirrorSpawnOrUpdate(
        String entityId,
        String entityType,
        String dimension,
        int hp,
        int maxHp,
        long seq
    ) {
        mirrorEntities.put(entityId, new MirrorEntity(entityId, entityType, dimension, hp, maxHp, seq));
    }

    public boolean removeMirror(String entityId) {
        return mirrorEntities.remove(entityId) != null;
    }

    /**
     * K-11 / K-15: On dimension change, purge mirrors belonging to other dimensions
     * so stale entities never ghost across dimensions.
     */
    public int purgeMirrorsOutsideDimension(String activeDimension) {
        int removed = 0;
        Iterator<Map.Entry<String, MirrorEntity>> it = mirrorEntities.entrySet().iterator();
        while (it.hasNext()) {
            Map.Entry<String, MirrorEntity> entry = it.next();
            if (!activeDimension.equals(entry.getValue().dimension)) {
                it.remove();
                removed++;
            }
        }
        return removed;
    }

    public int clearAllMirrors() {
        int count = mirrorEntities.size();
        mirrorEntities.clear();
        return count;
    }

    /**
     * K-10 / K-13: Mirror entities are strictly read-only and MUST NOT
     * execute local authoritative damage or AI simulation.
     */
    public boolean attemptMirrorLocalSimulation(String entityId) {
        MirrorEntity m = mirrorEntities.get(entityId);
        if (m != null && m.mirrorOnly) {
            mirrorSimulationBlocked.incrementAndGet();
            return false;
        }
        return false;
    }

    public void applyPlayerDeath() {
        this.playerAlive = false;
        this.playerHp = 0;
    }

    public void applyPlayerRespawn(String dimension, int hp) {
        this.playerAlive = true;
        this.playerHp = hp;
        this.playerDimension = dimension;
    }

    public int mirrorCount() {
        return mirrorEntities.size();
    }

    public MirrorEntity getMirror(String entityId) {
        return mirrorEntities.get(entityId);
    }

    public long getMirrorSimulationBlocked() {
        return mirrorSimulationBlocked.get();
    }

    public boolean isPlayerAlive() {
        return playerAlive;
    }

    public int getPlayerHp() {
        return playerHp;
    }

    public String getPlayerDimension() {
        return playerDimension;
    }
}
