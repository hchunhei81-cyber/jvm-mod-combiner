package com.jvmcombiner.agent;

import java.lang.reflect.Method;

/**
 * Read-only (and gated-write) reflection bridge for Create KineticBlockEntity & Contraption.
 * Fails closed when Create classes are absent (e.g. headless E2E or uncalibrated JAR).
 */
public final class CreateReflectionBridge {
    public record KineticSnapshot(
        double rpm,
        int stressSu,
        int capacitySu,
        boolean overstressed,
        double progressPct
    ) {}

    public enum ProbeStatus {
        BOUND,
        REFLECTION_BINDING_UNAVAILABLE
    }

    private static final String KINETIC_BE_CLASS =
        "com.simibubi.create.content.kinetics.base.KineticBlockEntity";

    private volatile boolean allowRealWorldMutation = false;

    public ProbeStatus probe() {
        try {
            GameClassLoaderResolver.resolveClass(KINETIC_BE_CLASS, null);
            return ProbeStatus.BOUND;
        } catch (Throwable ignored) {
            return ProbeStatus.REFLECTION_BINDING_UNAVAILABLE;
        }
    }

    public KineticSnapshot readKineticBlockEntity(Object blockEntity) {
        if (blockEntity == null) {
            return null;
        }
        try {
            Class<?> kineticClass = GameClassLoaderResolver.resolveClass(KINETIC_BE_CLASS, null);
            if (!kineticClass.isInstance(blockEntity)) {
                return null;
            }
            Method getSpeed = kineticClass.getMethod("getSpeed");
            Method calcStress = kineticClass.getMethod("calculateStressApplied");
            Method calcCap = kineticClass.getMethod("calculateAddedStressCapacity");
            Method isOver = kineticClass.getMethod("isOverStressed");

            double rpm = ((Number) getSpeed.invoke(blockEntity)).doubleValue();
            int stress = ((Number) calcStress.invoke(blockEntity)).intValue();
            int cap = ((Number) calcCap.invoke(blockEntity)).intValue();
            boolean over = (Boolean) isOver.invoke(blockEntity);

            return new KineticSnapshot(rpm, stress, cap, over, 0.0);
        } catch (Throwable ignored) {
            return null;
        }
    }

    public String applyGatedWrite(String action) {
        if (!allowRealWorldMutation) {
            return "RejectedRealWorldMutationDisabled";
        }
        if ("toggle_clutch".equals(action)
            || "set_target_rpm".equals(action)
            || "trigger_press".equals(action)) {
            return "GatedWriteAccepted:" + action;
        }
        return "RejectedUnknownAction";
    }

    public void setAllowRealWorldMutation(boolean allow) {
        this.allowRealWorldMutation = allow;
    }

    public boolean isAllowRealWorldMutation() {
        return allowRealWorldMutation;
    }
}
