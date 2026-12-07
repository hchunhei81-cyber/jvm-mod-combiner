import java.lang.reflect.Method;
import java.util.concurrent.Executor;

/**
 * Forge / NeoForge single-player IntegratedServer adapter.
 */
public final class NeoForgeServerAdapter {
    private NeoForgeServerAdapter() {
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

    private static boolean bool(Method method, Object receiver)
            throws Exception {
        Object value = invoke(method, receiver);
        if (!(value instanceof Boolean result)) {
            throw new IllegalStateException(
                    "Expected boolean from " + method.getName());
        }
        return result;
    }

    public static ServerAdapterRegistry.Binding refresh(
            ServerAdapterRegistry registry,
            Class<?> minecraftClass,
            Object minecraft) throws Exception {

        if (registry == null) {
            throw new IllegalArgumentException("registry is null");
        }

        ServerAdapterRegistry.Binding existing = registry.current();

        if (minecraftClass == null || minecraft == null) {
            if (existing != null) {
                registry.invalidate();
            }
            return null;
        }

        Method getInstance = minecraftClass.getMethod("getInstance");
        Method isLocalServer = minecraftClass.getMethod("isLocalServer");
        Method hasSingleplayerServer =
                minecraftClass.getMethod("hasSingleplayerServer");
        Method getSingleplayerServer =
                minecraftClass.getMethod("getSingleplayerServer");

        if (invoke(getInstance, null) != minecraft
                || !bool(isLocalServer, minecraft)
                || !bool(hasSingleplayerServer, minecraft)) {
            if (existing != null) {
                registry.invalidate();
            }
            return null;
        }

        Object server = invoke(getSingleplayerServer, minecraft);

        if (server == null) {
            if (existing != null) {
                registry.invalidate();
            }
            return null;
        }

        Class<?> serverClass = server.getClass();
        Method isRunning = serverClass.getMethod("isRunning");
        Method isStopped = serverClass.getMethod("isStopped");

        if (!bool(isRunning, server) || bool(isStopped, server)) {
            if (existing != null) {
                registry.invalidate();
            }
            return null;
        }

        if (existing != null && existing.server() == server
                && registry.isUsable(existing)) {
            return existing;
        }

        // MinecraftServer.executeIfPossible performs the server's own
        // stopped-state rejection before dispatching the task.
        Method executeIfPossible = serverClass.getMethod(
                "executeIfPossible", Runnable.class);

        ServerAdapterRegistry.TaskDispatcher dispatcher = task -> {
            try {
                executeIfPossible.invoke(server, task);
            } catch (java.lang.reflect.InvocationTargetException failure) {
                Throwable cause = failure.getCause();
                if (cause instanceof RuntimeException runtime) {
                    throw runtime;
                }
                throw new java.util.concurrent.RejectedExecutionException(
                        "MinecraftServer rejected task dispatch", cause);
            } catch (ReflectiveOperationException failure) {
                throw new java.util.concurrent.RejectedExecutionException(
                        "Cannot invoke executeIfPossible", failure);
            }
        };

        ServerAdapterRegistry.LifecycleProbe probe = candidate -> {
            if (candidate != server) {
                return false;
            }

            if (invoke(getInstance, null) != minecraft
                    || !bool(isLocalServer, minecraft)
                    || !bool(hasSingleplayerServer, minecraft)
                    || invoke(getSingleplayerServer, minecraft) != server) {
                return false;
            }

            return bool(isRunning, server) && !bool(isStopped, server);
        };

        return registry.bindDispatched(server, dispatcher, probe);
    }
}
