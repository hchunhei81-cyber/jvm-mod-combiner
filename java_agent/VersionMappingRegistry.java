package com.jvmcombiner.agent;

import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * Dynamic Minecraft version mapping registry for CombinerBusAgent.
 *
 * <p>Decouples method/field lookup from hardcoded MC 1.21.4 names so the agent
 * can run across 1.20.1, 1.20.4, 1.21.1, 1.21.4, and unknown future versions
 * with ordered Mojmap / Intermediary / SRG candidate fallbacks.
 */
public final class VersionMappingRegistry {
    public record VersionProfile(
        String mcVersion,
        int requiredJavaMajor,
        String mappingFamily,
        Map<String, String[]> symbols
    ) {
        public String[] candidates(String symbolKey, String... defaults) {
            if (symbols != null && symbols.containsKey(symbolKey)) {
                return symbols.get(symbolKey);
            }
            return defaults;
        }
    }

    private static final String[] COMMON_GET_BLOCK_STATE = {"getBlockState", "method_8320", "m_8055_"};
    private static final String[] COMMON_SET_BLOCK = {"setBlock", "method_8652", "m_7731_"};
    private static final String[] COMMON_GET_BLOCK = {"getBlock", "method_26204", "m_60734_"};
    private static final String[] COMMON_GET_KEY = {"getKey", "method_10221", "m_7981_"};
    private static final String[] COMMON_TRY_PARSE_RL = {"tryParse", "method_12829", "m_135820_"};
    private static final String[] COMMON_MC_INSTANCE = {"getInstance", "method_1551", "m_91087_"};
    private static final String[] COMMON_MC_LEVEL = {"level", "field_1687", "f_91073_"};
    private static final String[] COMMON_MC_PLAYER = {"player", "field_1724", "f_91074_"};
    private static final String[] COMMON_MC_EXECUTE = {"execute", "method_40000", "m_18691_"};
    private static final String[] COMMON_DISCARD = {"discard", "method_31472", "m_146870_"};
    private static final String[] COMMON_GET_VALUES = {"getValues", "method_11656", "m_61148_"};
    private static final String[] COMMON_GET_NAME = {"getName", "method_11899", "m_61708_"};
    private static final String[] COMMON_GET_SER_NAME = {"getSerializedName", "method_15434", "m_7912_"};

    private static final Map<String, VersionProfile> PROFILES;
    private static final VersionProfile GENERIC_PROFILE;

    static {
        Map<String, String[]> genericSymbols = new LinkedHashMap<>();
        genericSymbols.put("Level.getBlockState", COMMON_GET_BLOCK_STATE);
        genericSymbols.put("Level.setBlock", COMMON_SET_BLOCK);
        genericSymbols.put("BlockState.getBlock", COMMON_GET_BLOCK);
        genericSymbols.put("Registry.getKey", COMMON_GET_KEY);
        genericSymbols.put("ResourceLocation.tryParse", COMMON_TRY_PARSE_RL);
        genericSymbols.put("Minecraft.getInstance", COMMON_MC_INSTANCE);
        genericSymbols.put("Minecraft.level", COMMON_MC_LEVEL);
        genericSymbols.put("Minecraft.player", COMMON_MC_PLAYER);
        genericSymbols.put("Minecraft.execute", COMMON_MC_EXECUTE);
        genericSymbols.put("Entity.discard", COMMON_DISCARD);
        genericSymbols.put("StateHolder.getValues", COMMON_GET_VALUES);
        genericSymbols.put("Property.getName", COMMON_GET_NAME);
        genericSymbols.put("StringRepresentable.getSerializedName", COMMON_GET_SER_NAME);
        Map<String, String[]> roGeneric = Collections.unmodifiableMap(genericSymbols);

        GENERIC_PROFILE = new VersionProfile("generic", 17, "auto", roGeneric);

        Map<String, VersionProfile> map = new LinkedHashMap<>();
        map.put("1.20.1", new VersionProfile("1.20.1", 17, "mojmap/srg/intermediary", roGeneric));
        map.put("1.20.4", new VersionProfile("1.20.4", 17, "mojmap/srg/intermediary", roGeneric));
        map.put("1.21.1", new VersionProfile("1.21.1", 21, "mojmap/intermediary", roGeneric));
        map.put("1.21.4", new VersionProfile("1.21.4", 21, "mojmap/intermediary", roGeneric));
        PROFILES = Collections.unmodifiableMap(map);
    }

    private VersionMappingRegistry() {}

    /**
     * Detects the active MC version from system property, environment variable,
     * or defaults cleanly to "1.21.4" for backwards compatibility.
     */
    public static String detectActiveMcVersion() {
        String prop = System.getProperty("combiner.mc.version");
        if (prop != null && !prop.isBlank()) {
            return prop.trim();
        }
        String env = System.getenv("MC_VERSION");
        if (env != null && !env.isBlank()) {
            return env.trim();
        }
        return "1.21.4";
    }

    /**
     * Resolves the best matching mapping profile for any MC version string.
     * Order: exact match -> same major.minor series -> generic fallback.
     */
    public static VersionProfile resolveProfile(String mcVersion) {
        if (mcVersion == null || mcVersion.isBlank()) {
            return GENERIC_PROFILE;
        }
        String normalized = mcVersion.trim();
        VersionProfile exact = PROFILES.get(normalized);
        if (exact != null) {
            return exact;
        }
        int[] parts = parseMajorMinor(normalized);
        if (parts != null) {
            String prefix = parts[0] + "." + parts[1] + ".";
            for (VersionProfile candidate : PROFILES.values()) {
                if (candidate.mcVersion().startsWith(prefix)) {
                    int javaMajor = (parts[0] > 1 || (parts[0] == 1 && parts[1] >= 21)) ? 21 : 17;
                    return new VersionProfile(normalized, javaMajor, candidate.mappingFamily(), candidate.symbols());
                }
            }
            int javaMajor = (parts[0] > 1 || (parts[0] == 1 && parts[1] >= 21)) ? 21 : 17;
            return new VersionProfile(normalized, javaMajor, "auto", GENERIC_PROFILE.symbols());
        }
        return GENERIC_PROFILE;
    }

    private static int[] parseMajorMinor(String v) {
        String[] segs = v.split("\\.");
        if (segs.length < 2) return null;
        try {
            return new int[]{Integer.parseInt(segs[0]), Integer.parseInt(segs[1])};
        } catch (NumberFormatException ignored) {
            return null;
        }
    }

    public static void main(String[] args) {
        VersionProfile p1214 = resolveProfile("1.21.4");
        assertEq("1.21.4", p1214.mcVersion(), "exact 1.21.4");
        if (p1214.requiredJavaMajor() != 21) throw new AssertionError("1.21.4 requires Java 21");

        VersionProfile p1201 = resolveProfile("1.20.1");
        assertEq("1.20.1", p1201.mcVersion(), "exact 1.20.1");
        if (p1201.requiredJavaMajor() != 17) throw new AssertionError("1.20.1 requires Java 17");
        if (p1201.candidates("Level.getBlockState").length < 3) {
            throw new AssertionError("1.20.1 should include mojmap + intermediary + srg");
        }

        VersionProfile p1215 = resolveProfile("1.21.5");
        if (p1215.requiredJavaMajor() != 21) throw new AssertionError("1.21.5 series fallback requires Java 21");

        VersionProfile p1192 = resolveProfile("1.19.2");
        if (p1192.requiredJavaMajor() != 17) throw new AssertionError("1.19.2 fallback requires Java 17");

        VersionProfile pBad = resolveProfile("");
        assertEq("generic", pBad.mcVersion(), "empty falls back to generic");

        System.out.println("VersionMappingRegistry self-test PASS (profiles=" + PROFILES.size() + ")");
    }

    private static void assertEq(String expected, String actual, String msg) {
        if (!expected.equals(actual)) {
            throw new AssertionError(msg + ": expected=" + expected + " actual=" + actual);
        }
    }
}
