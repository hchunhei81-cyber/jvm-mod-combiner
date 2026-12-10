package com.jvmcombiner.agent;

import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Isolated self-test for CreateReflectionBridge, GameClassLoaderResolver,
 * and MinecraftWorldBridge.submitOnGameThread without requiring a real Create JAR.
 */
public final class CreateReflectionSelfTest {
    public static void main(String[] args) {
        CreateReflectionBridge bridge = new CreateReflectionBridge();
        if (bridge.probe() != CreateReflectionBridge.ProbeStatus.REFLECTION_BINDING_UNAVAILABLE) {
            throw new AssertionError("Expected REFLECTION_BINDING_UNAVAILABLE in headless mode");
        }
        if (!"RejectedRealWorldMutationDisabled".equals(bridge.applyGatedWrite("trigger_press"))) {
            throw new AssertionError("Expected gated write to be disabled by default");
        }
        bridge.setAllowRealWorldMutation(true);
        if (!"GatedWriteAccepted:trigger_press".equals(bridge.applyGatedWrite("trigger_press"))) {
            throw new AssertionError("Expected whitelisted gated write to be accepted when enabled");
        }
        if (!"RejectedUnknownAction".equals(bridge.applyGatedWrite("unknown_op"))) {
            throw new AssertionError("Expected unknown action to be rejected");
        }

        MinecraftWorldBridge world = new MinecraftWorldBridge("fabric");
        long epoch = world.loadWorld("minecraft:overworld");
        AtomicBoolean ran = new AtomicBoolean(false);
        if (!world.submitOnGameThread(() -> ran.set(true), epoch) || !ran.get()) {
            throw new AssertionError("Expected task to run for matching worldEpoch");
        }
        if (world.submitOnGameThread(() -> {}, epoch - 1)) {
            throw new AssertionError("Expected stale worldEpoch task to be discarded");
        }
        System.out.println("CreateReflectionSelfTest PASS");
    }
}
