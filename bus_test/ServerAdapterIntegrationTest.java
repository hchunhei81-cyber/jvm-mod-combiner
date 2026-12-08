import java.util.concurrent.Executor;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.atomic.AtomicInteger;

import net.fabricmc.loader.api.FabricLoader;
import net.fabricmc.loader.api.MappingResolver;

public final class ServerAdapterIntegrationTest {
    private static int assertions;

    private static void check(boolean value, String message) {
        assertions++;
        if (!value) {
            throw new AssertionError(message);
        }
    }

    private static void expectIllegalState(
            ThrowingRunnable action, String message) throws Exception {
        try {
            action.run();
        } catch (IllegalStateException expected) {
            check(true, message);
            return;
        }
        check(false, message);
    }

    @FunctionalInterface
    private interface ThrowingRunnable {
        void run() throws Exception;
    }

    public static final class FakeIntegratedServer implements Executor {
        public boolean running = true;
        public boolean stopping;

        public boolean isRunning() {
            return running;
        }

        public boolean isStopping() {
            return stopping;
        }

        @Override
        public void execute(Runnable task) {
            task.run();
        }
    }

    public static final class FakeMinecraftClient {
        public FakeIntegratedServer server;

        public FakeMinecraftClient(FakeIntegratedServer server) {
            this.server = server;
        }

        public FakeIntegratedServer getIntegratedServer() {
            return server;
        }
    }

    public static final class FakeMappingResolver
            implements MappingResolver {
        boolean classMappingChecked;
        boolean methodMappingChecked;
        boolean runningMappingChecked;
        boolean stoppingMappingChecked;

        @Override
        public String mapClassName(String namespace, String className) {
            classMappingChecked =
                    "intermediary".equals(namespace)
                    && "net.minecraft.class_3176".equals(className);
            return ServerAdapterIntegrationTest
                    .FakeIntegratedServer.class.getName();
        }

        @Override
        public String mapMethodName(
                String namespace,
                String owner,
                String name,
                String descriptor) {
            methodMappingChecked |=
                    "intermediary".equals(namespace)
                    && "net.minecraft.class_310".equals(owner)
                    && "method_1576".equals(name)
                    && "()Lnet/minecraft/class_1132;".equals(descriptor);

            if ("intermediary".equals(namespace)
                    && "net.minecraft.class_1132".equals(owner)
                    && "()Z".equals(descriptor)) {
                if ("method_3806".equals(name)) {
                    runningMappingChecked = true;
                    return "isRunning";
                }
                if ("method_16043".equals(name)) {
                    stoppingMappingChecked = true;
                    return "isStopping";
                }
            }

            return "getIntegratedServer";
        }
    }

    public static final class FakeFabricLoader extends FabricLoader {
        private final MappingResolver resolver;

        FakeFabricLoader(MappingResolver resolver) {
            this.resolver = resolver;
        }

        @Override
        public MappingResolver getMappingResolver() {
            return resolver;
        }
    }

    private static void testFabricPublicApiAndLifecycle()
            throws Exception {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        FakeMappingResolver resolver = new FakeMappingResolver();
        FakeFabricLoader loader = new FakeFabricLoader(resolver);
        FabricLoader.setInstance(loader);

        FakeIntegratedServer firstServer = new FakeIntegratedServer();
        FakeMinecraftClient client = new FakeMinecraftClient(firstServer);

        ServerAdapterRegistry.Binding first =
                FabricServerAdapter.refresh(registry, loader, client);

        check(first != null, "Fabric binding created");
        check(first.server() == firstServer,
                "Fabric binds actual IntegratedServer instance");
        check(resolver.classMappingChecked,
                "Fabric class mapping uses intermediary namespace");
        check(resolver.methodMappingChecked,
                "Fabric method mapping uses exact intermediary descriptor");
        check(resolver.runningMappingChecked,
                "Fabric maps MinecraftServer isRunning intermediary method");
        check(resolver.stoppingMappingChecked,
                "Fabric maps MinecraftServer isStopping intermediary method");

        AtomicInteger ran = new AtomicInteger();
        check(registry.submit(first, ran::incrementAndGet)
                        == ServerAdapterRegistry.SubmitResult.SUBMITTED,
                "Fabric server accepts task");
        check(ran.get() == 1, "Fabric server executes task");

        check(FabricServerAdapter.refresh(registry, loader, client) == first,
                "Fabric refresh reuses same live binding");

        firstServer.running = false;
        check(FabricServerAdapter.refresh(registry, loader, client) == null,
                "Fabric refuses server whose running flag is false");
        check(!first.isValid(),
                "Fabric running=false invalidates existing binding");
        check(registry.current() == null,
                "Fabric running=false leaves registry unbound");

        firstServer.running = true;
        ServerAdapterRegistry.Binding restarted =
                FabricServerAdapter.refresh(registry, loader, client);
        check(restarted != null && restarted.server() == firstServer,
                "Fabric can bind a live server after lifecycle recovery");

        firstServer.stopping = true;
        check(FabricServerAdapter.refresh(registry, loader, client) == null,
                "Fabric refuses server whose stopping flag is true");
        check(!restarted.isValid(),
                "Fabric stopping=true invalidates existing binding");
        check(registry.current() == null,
                "Fabric stopping=true leaves registry unbound");

        firstServer.stopping = false;
        ServerAdapterRegistry.Binding activeAgain =
                FabricServerAdapter.refresh(registry, loader, client);
        check(activeAgain != null && activeAgain.server() == firstServer,
                "Fabric rebinds after stopping flag clears");

        firstServer.stopping = true;
        check(!registry.isUsable(activeAgain),
                "Fabric lifecycle probe rejects server stopping after binding");
        firstServer.stopping = false;

        FakeIntegratedServer secondServer = new FakeIntegratedServer();
        client.server = secondServer;

        ServerAdapterRegistry.Binding second =
                FabricServerAdapter.refresh(registry, loader, client);

        check(second != null && second.server() == secondServer,
                "Fabric replacement server is rebound");
        check(!activeAgain.isValid(),
                "Fabric old binding invalidated after replacement");

        client.server = null;
        check(FabricServerAdapter.refresh(registry, loader, client) == null,
                "Fabric null server returns no binding");
        check(!second.isValid(),
                "Fabric null server invalidates previous binding");
        check(registry.current() == null,
                "Fabric null server leaves registry unbound");
    }

    private static void testFabricIdentityAndTypeChecks()
            throws Exception {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();

        FakeMappingResolver resolver = new FakeMappingResolver();
        FakeFabricLoader installed = new FakeFabricLoader(resolver);
        FakeFabricLoader impostor = new FakeFabricLoader(resolver);
        FabricLoader.setInstance(installed);

        FakeMinecraftClient client =
                new FakeMinecraftClient(new FakeIntegratedServer());

        expectIllegalState(
                () -> FabricServerAdapter.refresh(
                        registry, impostor, client),
                "Fabric rejects loader singleton identity mismatch");

        FakeFabricLoader correct = new FakeFabricLoader(resolver);
        FabricLoader.setInstance(correct);

        client.server = null;
        check(FabricServerAdapter.refresh(registry, correct, client) == null,
                "Fabric handles absent integrated server");

    }

    public static final class FakeNeoServer {
        public boolean running = true;
        public boolean stopped;
        public boolean rejectDispatch;
        public boolean queueTasks;
        public Runnable pending;

        public boolean isRunning() {
            return running;
        }

        public boolean isStopped() {
            return stopped;
        }

        public void executeIfPossible(Runnable task) {
            if (rejectDispatch || stopped || !running) {
                throw new RejectedExecutionException("server stopping");
            }
            if (queueTasks) {
                pending = task;
            } else {
                task.run();
            }
        }
    }

    public static final class FakeNeoMinecraft {
        public static FakeNeoMinecraft instance;

        public boolean local = true;
        public boolean hasServer = true;
        public FakeNeoServer server;

        public FakeNeoMinecraft(FakeNeoServer server) {
            this.server = server;
        }

        public static FakeNeoMinecraft getInstance() {
            return instance;
        }

        public boolean isLocalServer() {
            return local;
        }

        public boolean hasSingleplayerServer() {
            return hasServer;
        }

        public FakeNeoServer getSingleplayerServer() {
            return server;
        }
    }

    private static void testNeoForgeDispatchAndLifecycle()
            throws Exception {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        FakeNeoServer firstServer = new FakeNeoServer();
        FakeNeoMinecraft minecraft = new FakeNeoMinecraft(firstServer);
        FakeNeoMinecraft.instance = minecraft;

        ServerAdapterRegistry.Binding first =
                NeoForgeServerAdapter.refresh(
                        registry, FakeNeoMinecraft.class, minecraft);

        check(first != null, "NeoForge binding created");
        check(first.server() == firstServer,
                "NeoForge binds current singleplayer server");

        AtomicInteger ran = new AtomicInteger();
        check(registry.submit(first, ran::incrementAndGet)
                        == ServerAdapterRegistry.SubmitResult.SUBMITTED,
                "NeoForge executeIfPossible accepts task");
        check(ran.get() == 1,
                "NeoForge executeIfPossible executes task");

        firstServer.rejectDispatch = true;
        check(registry.submit(first, ran::incrementAndGet)
                        == ServerAdapterRegistry.SubmitResult.REJECTED,
                "NeoForge dispatch rejection is propagated");
        check(ran.get() == 1,
                "rejected NeoForge task does not execute");
        firstServer.rejectDispatch = false;

        firstServer.queueTasks = true;
        check(registry.submit(first, ran::incrementAndGet)
                        == ServerAdapterRegistry.SubmitResult.SUBMITTED,
                "NeoForge delayed task accepted");
        check(firstServer.pending != null,
                "NeoForge task queued by server dispatcher");

        firstServer.running = false;
        Runnable stale = firstServer.pending;
        firstServer.pending = null;
        stale.run();

        check(ran.get() == 1,
                "queued NeoForge task blocked after server stops");

        FakeNeoServer replacementServer = new FakeNeoServer();
        minecraft.server = replacementServer;

        ServerAdapterRegistry.Binding replacement =
                NeoForgeServerAdapter.refresh(
                        registry, FakeNeoMinecraft.class, minecraft);

        check(replacement != null
                        && replacement.server() == replacementServer,
                "NeoForge replacement server is rebound");
        check(!first.isValid(),
                "NeoForge previous binding invalidated");

        replacementServer.stopped = true;
        check(NeoForgeServerAdapter.refresh(
                        registry, FakeNeoMinecraft.class, minecraft) == null,
                "NeoForge stopped server is not bound");
        check(!replacement.isValid(),
                "NeoForge stopped server invalidates binding");
        check(registry.current() == null,
                "NeoForge stopped server leaves registry unbound");
    }

    private static void testNeoForgeSingletonAndLocalChecks()
            throws Exception {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        FakeNeoServer server = new FakeNeoServer();
        FakeNeoMinecraft minecraft = new FakeNeoMinecraft(server);
        FakeNeoMinecraft.instance = minecraft;

        ServerAdapterRegistry.Binding binding =
                NeoForgeServerAdapter.refresh(
                        registry, FakeNeoMinecraft.class, minecraft);
        check(binding != null, "NeoForge precondition binding created");

        FakeNeoMinecraft.instance = new FakeNeoMinecraft(server);
        check(NeoForgeServerAdapter.refresh(
                        registry, FakeNeoMinecraft.class, minecraft) == null,
                "NeoForge rejects Minecraft singleton identity mismatch");
        check(!binding.isValid(),
                "NeoForge singleton mismatch invalidates binding");

        FakeNeoMinecraft nonLocal = new FakeNeoMinecraft(server);
        nonLocal.local = false;
        FakeNeoMinecraft.instance = nonLocal;
        check(NeoForgeServerAdapter.refresh(
                        registry, FakeNeoMinecraft.class, nonLocal) == null,
                "NeoForge rejects non-local server");
    }

    public static void main(String[] args) throws Exception {
        testFabricPublicApiAndLifecycle();
        testFabricIdentityAndTypeChecks();
        testNeoForgeDispatchAndLifecycle();
        testNeoForgeSingletonAndLocalChecks();

        System.out.println(
                "[ServerAdapterIntegrationTest] PASS assertions=" + assertions);
    }
}
