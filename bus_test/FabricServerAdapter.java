import java.lang.reflect.Method;
import java.util.concurrent.Executor;

/**
 * Fabric IntegratedServer adapter.
 *
 * Runtime names are resolved through Fabric MappingResolver.
 * No Minecraft classes are linked at compile time.
 */
public final class FabricServerAdapter {
    private static final String INTERMEDIARY = "intermediary";
    private static final String CLIENT_OWNER = "net.minecraft.class_310";
    private static final String CLIENT_SERVER_METHOD = "method_1576";
    private static final String CLIENT_SERVER_DESCRIPTOR =
            "()Lnet/minecraft/class_1132;";
    private static final String INTEGRATED_SERVER =
            "net.minecraft.class_3176";
    private static final String SERVER_OWNER = "net.minecraft.class_1132";
    private static final String SERVER_IS_RUNNING = "method_3806";
    private static final String SERVER_IS_STOPPING = "method_16043";
    private static final String BOOLEAN_DESCRIPTOR = "()Z";

    private FabricServerAdapter() {
    }

    private static Object invoke(Method method, Object receiver)
            throws Exception {
        try {
            return method.invoke(receiver);
        } catch (java.lang.reflect.InvocationTargetException failure) {
            Throwable cause = failure.getCause();
            if (cause instanceof Exception exception) {
                throw exception;
            }
            throw new IllegalStateException(cause);
        }
    }

    private static Object invokeMap(
            Method method, Object receiver, Object... args)
            throws Exception {
        try {
            return method.invoke(receiver, args);
        } catch (java.lang.reflect.InvocationTargetException failure) {
            Throwable cause = failure.getCause();
            if (cause instanceof Exception exception) {
                throw exception;
            }
            throw new IllegalStateException(cause);
        }
    }

    public static ServerAdapterRegistry.Binding refresh(
            ServerAdapterRegistry registry,
            Object fabricLoader,
            Object minecraftClient) throws Exception {

        if (registry == null) {
            throw new IllegalArgumentException("registry is null");
        }

        ServerAdapterRegistry.Binding existing = registry.current();

        if (fabricLoader == null || minecraftClient == null) {
            if (existing != null) {
                registry.invalidate();
            }
            return null;
        }

        ClassLoader loader = minecraftClient.getClass().getClassLoader();

        // Reflect through Fabric's public API types, never the concrete
        // implementation classes (which may be non-public).
        Class<?> fabricLoaderApi = Class.forName(
                "net.fabricmc.loader.api.FabricLoader",
                false,
                fabricLoader.getClass().getClassLoader());

        Method getInstance = fabricLoaderApi.getMethod("getInstance");
        Object apiInstance = invoke(getInstance, null);
        if (apiInstance != fabricLoader) {
            throw new IllegalStateException(
                    "FabricLoader instance identity mismatch");
        }

        Method getMappingResolver =
                fabricLoaderApi.getMethod("getMappingResolver");
        Object resolver = invoke(getMappingResolver, fabricLoader);

        if (resolver == null) {
            throw new IllegalStateException("Fabric MappingResolver unavailable");
        }

        Class<?> mappingResolverApi = Class.forName(
                "net.fabricmc.loader.api.MappingResolver",
                false,
                fabricLoaderApi.getClassLoader());

        if (!mappingResolverApi.isInstance(resolver)) {
            throw new IllegalStateException(
                    "Resolver does not implement public MappingResolver API");
        }

        Method mapClassName = mappingResolverApi.getMethod(
                "mapClassName", String.class, String.class);
        Method mapMethodName = mappingResolverApi.getMethod(
                "mapMethodName",
                String.class, String.class, String.class, String.class);

        String integratedName = (String) invokeMap(
                mapClassName, resolver, INTERMEDIARY, INTEGRATED_SERVER);
        String clientMethodName = (String) invokeMap(
                mapMethodName,
                resolver,
                INTERMEDIARY,
                CLIENT_OWNER,
                CLIENT_SERVER_METHOD,
                CLIENT_SERVER_DESCRIPTOR);

        String isRunningName = (String) invokeMap(
                mapMethodName,
                resolver,
                INTERMEDIARY,
                SERVER_OWNER,
                SERVER_IS_RUNNING,
                BOOLEAN_DESCRIPTOR);

        String isStoppingName = (String) invokeMap(
                mapMethodName,
                resolver,
                INTERMEDIARY,
                SERVER_OWNER,
                SERVER_IS_STOPPING,
                BOOLEAN_DESCRIPTOR);

        Class<?> integratedClass = Class.forName(
                integratedName.replace('/', '.'), false, loader);

        Method getServer = minecraftClient.getClass().getMethod(
                clientMethodName);
        Method isRunning = integratedClass.getMethod(isRunningName);
        Method isStopping = integratedClass.getMethod(isStoppingName);

        Object server = invoke(getServer, minecraftClient);

        if (server == null) {
            if (existing != null) {
                registry.invalidate();
            }
            return null;
        }

        if (!integratedClass.isInstance(server)) {
            throw new IllegalStateException(
                    "MinecraftClient server is not IntegratedServer: "
                            + server.getClass().getName());
        }

        if (!Boolean.TRUE.equals(invoke(isRunning, server))
                || Boolean.TRUE.equals(invoke(isStopping, server))) {
            if (existing != null) {
                registry.invalidate();
            }
            return null;
        }

        if (existing != null && existing.server() == server
                && registry.isUsable(existing)) {
            return existing;
        }

        if (!(server instanceof Executor executor)) {
            throw new IllegalStateException(
                    "IntegratedServer does not implement Executor");
        }

        ServerAdapterRegistry.LifecycleProbe probe = candidate -> {
            if (candidate != server) {
                return false;
            }
            Object current = invoke(getServer, minecraftClient);
            return current == server
                    && integratedClass.isInstance(current)
                    && Boolean.TRUE.equals(invoke(isRunning, current))
                    && !Boolean.TRUE.equals(invoke(isStopping, current));
        };

        return registry.bind(server, executor, probe);
    }
}
