package com.jvmcombiner.agent;

import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/**
 * O-3..O-16: Cross-Loader Create mechanical state & interaction bridge.
 * - Fabric: authoritative RPM, stress, progress, recipe, and state_version settlement.
 * - NeoForge: read-only mechanical mirror + GUI state (never mutates authoritative state).
 * - Forge: strictly isolated.
 */
public final class MechanicalBridge {
    public static final class MechanicalState {
        public final String entityId;
        public final String blockId;
        public double rpm;
        public double angleDeg;
        public int stressUnits;
        public int stressCapacity;
        public double progress;
        public boolean powered;
        public String recipeId;
        public long worldEpoch;
        public long stateVersion;

        public MechanicalState(
            String entityId,
            String blockId,
            double rpm,
            double angleDeg,
            int stressUnits,
            int stressCapacity,
            double progress,
            boolean powered,
            String recipeId,
            long worldEpoch,
            long stateVersion
        ) {
            this.entityId = entityId;
            this.blockId = blockId;
            this.rpm = rpm;
            this.angleDeg = angleDeg;
            this.stressUnits = stressUnits;
            this.stressCapacity = stressCapacity;
            this.progress = progress;
            this.powered = powered;
            this.recipeId = recipeId;
            this.worldEpoch = worldEpoch;
            this.stateVersion = stateVersion;
        }
    }

    public static final class InteractionResult {
        public final String status;
        public final long newStateVersion;
        public final double progress;

        public InteractionResult(String status, long newStateVersion, double progress) {
            this.status = status;
            this.newStateVersion = newStateVersion;
            this.progress = progress;
        }
    }

    private final Map<String, MechanicalState> authEntities = new ConcurrentHashMap<>();
    private final Map<String, MechanicalState> mirrorEntities = new ConcurrentHashMap<>();
    private final Map<String, InteractionResult> processedRequests = Collections.synchronizedMap(
        new LinkedHashMap<>(4096, 0.75f, false) {
            @Override
            protected boolean removeEldestEntry(Map.Entry<String, InteractionResult> eldest) {
                return size() > 4096;
            }
        }
    );

    public MechanicalState upsertAuthoritative(
        String entityId,
        String blockId,
        double rpm,
        double angleDeg,
        int stressUnits,
        int stressCapacity,
        double progress,
        boolean powered,
        String recipeId,
        long worldEpoch,
        long stateVersion
    ) {
        MechanicalState st = new MechanicalState(
            entityId, blockId, rpm, angleDeg, stressUnits, stressCapacity,
            progress, powered, recipeId, worldEpoch, stateVersion
        );
        authEntities.put(entityId, st);
        return st;
    }

    public InteractionResult settleInteraction(
        String requestId,
        String sourceLoader,
        String targetEntityId,
        String action,
        long expectedVersion
    ) {
        InteractionResult cached = processedRequests.get(requestId);
        if (cached != null) {
            return new InteractionResult("DuplicateIgnored", cached.newStateVersion, cached.progress);
        }
        if ("forge".equals(sourceLoader)) {
            InteractionResult rejected = new InteractionResult("RejectedAuthority", 0L, 0.0);
            processedRequests.put(requestId, rejected);
            return rejected;
        }
        MechanicalState st = authEntities.get(targetEntityId);
        if (st == null) {
            return new InteractionResult("RejectedUnknownEntity", 0L, 0.0);
        }
        if (st.stateVersion != expectedVersion) {
            return new InteractionResult("RejectedStaleVersion", st.stateVersion, st.progress);
        }
        if (st.stressUnits > st.stressCapacity) {
            return new InteractionResult("RejectedStressOverload", st.stateVersion, st.progress);
        }
        if ("trigger_press".equals(action)) {
            st.progress = Math.min(1.0, st.progress + 0.5);
        } else if ("toggle_clutch".equals(action)) {
            st.powered = !st.powered;
            if (!st.powered) {
                st.rpm = 0.0;
            }
        }
        st.stateVersion += 1;
        InteractionResult applied = new InteractionResult("Applied", st.stateVersion, st.progress);
        processedRequests.put(requestId, applied);
        return applied;
    }

    public void applyMirror(MechanicalState mirror) {
        mirrorEntities.put(mirror.entityId, mirror);
    }

    public int clearMirrors() {
        int count = mirrorEntities.size();
        mirrorEntities.clear();
        return count;
    }

    public int mirrorCount() {
        return mirrorEntities.size();
    }

    public MechanicalState getAuthoritative(String entityId) {
        return authEntities.get(entityId);
    }

    public MechanicalState getMirror(String entityId) {
        return mirrorEntities.get(entityId);
    }
}
