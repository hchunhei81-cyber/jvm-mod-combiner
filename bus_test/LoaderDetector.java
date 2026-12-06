import java.util.Locale;

public final class LoaderDetector {
    private LoaderDetector() {}

    public static String resolve(String systemProperty, String agentArgs) {
        boolean hasProperty = systemProperty != null && !systemProperty.isBlank();
        boolean hasAgentArgs = agentArgs != null && !agentArgs.isBlank();

        if (hasProperty && hasAgentArgs) {
            String propertyName = normalize(systemProperty);
            String agentName = normalize(agentArgs);

            if ("unknown".equals(propertyName) ||
                    "unknown".equals(agentName) ||
                    !propertyName.equals(agentName)) {
                return "unknown";
            }

            return propertyName;
        }

        if (hasProperty) {
            return normalize(systemProperty);
        }

        return normalize(agentArgs);
    }

    public static String normalize(String value) {
        if (value == null || value.isBlank()) {
            return "unknown";
        }

        String normalized = value
            .trim()
            .toLowerCase(Locale.ROOT)
            .replace("-sandbox", "");

        return switch (normalized) {
            case "fabric" -> "fabric";
            case "forge" -> "forge";
            case "neoforge" -> "neoforge";
            default -> "unknown";
        };
    }
}
