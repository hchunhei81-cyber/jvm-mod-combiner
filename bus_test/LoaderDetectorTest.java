public final class LoaderDetectorTest {
    private static int passed;

    private LoaderDetectorTest() {}

    private static void check(String name, String actual, String expected) {
        if (!expected.equals(actual)) {
            throw new AssertionError(
                    name + ": expected " + expected + ", got " + actual);
        }
        passed++;
        System.out.println("[PASS] " + name);
    }

    public static void main(String[] args) {
        check("property only",
                LoaderDetector.resolve("fabric", null), "fabric");
        check("agent args only",
                LoaderDetector.resolve(null, "NeoForge-Sandbox"), "neoforge");
        check("blank property falls back to agent args",
                LoaderDetector.resolve("  ", "Forge-Sandbox"), "forge");
        check("matching identities",
                LoaderDetector.resolve("FABRIC", "fabric-sandbox"), "fabric");

        check("conflicting identities fail closed",
                LoaderDetector.resolve("fabric", "neoforge-sandbox"), "unknown");
        check("unknown property fails closed",
                LoaderDetector.resolve("invalid", "fabric"), "unknown");
        check("unknown agent args fail closed",
                LoaderDetector.resolve("fabric", "invalid"), "unknown");
        check("invalid property does not fall back",
                LoaderDetector.resolve("invalid", "  "), "unknown");
        check("both missing",
                LoaderDetector.resolve(null, null), "unknown");
        check("both blank",
                LoaderDetector.resolve(" ", "\\t"), "unknown");

        check("unsupported loader normalization",
                LoaderDetector.normalize("quilt"), "unknown");
        check("sandbox suffix normalization",
                LoaderDetector.normalize(" NeoForge-Sandbox "), "neoforge");

        System.out.println(
                "[PASS] LoaderDetector tests: " + passed + "/12");
    }
}
