import java.util.concurrent.Executor;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

public final class ServerAdapterRegistryTest {
    private static int assertions;

    private static void check(boolean value, String message) {
        assertions++;
        if (!value) {
            throw new AssertionError(message);
        }
    }

    private static void testBindAndDispatch() {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        Object server = new Object();
        AtomicInteger ran = new AtomicInteger();

        ServerAdapterRegistry.Binding binding = registry.bind(
                server, Runnable::run, ignored -> true);

        check(binding != null, "binding created");
        check(registry.isCurrent(binding), "binding current");
        check(registry.isUsable(binding), "binding usable");

        ServerAdapterRegistry.SubmitResult result =
                registry.submit(binding, ran::incrementAndGet);

        check(result == ServerAdapterRegistry.SubmitResult.SUBMITTED,
                "task accepted");
        check(ran.get() == 1, "direct executor ran inline");
    }

    private static void testReplacementInvalidatesOldBinding() {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        Object first = new Object();
        Object second = new Object();

        ServerAdapterRegistry.Binding old = registry.bind(
                first, Runnable::run, ignored -> true);
        ServerAdapterRegistry.Binding replacement = registry.bind(
                second, Runnable::run, ignored -> true);

        check(old != null && replacement != null, "both bindings created");
        check(!old.isValid(), "old binding invalidated");
        check(!registry.isCurrent(old), "old binding no longer current");
        check(registry.isCurrent(replacement), "replacement current");
        check(old.generation() < replacement.generation(),
                "generation increases");
    }

    private static void testQueuedTaskRevalidates() {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        AtomicBoolean usable = new AtomicBoolean(true);
        AtomicInteger ran = new AtomicInteger();
        AtomicInteger queued = new AtomicInteger();

        Executor delayed = task -> {
            queued.incrementAndGet();
            pending[0] = task;
        };

        ServerAdapterRegistry.Binding binding = registry.bind(
                new Object(), delayed, ignored -> usable.get());

        check(binding != null, "delayed binding created");

        ServerAdapterRegistry.SubmitResult result =
                registry.submit(binding, ran::incrementAndGet);

        check(result == ServerAdapterRegistry.SubmitResult.SUBMITTED,
                "delayed task accepted");
        check(queued.get() == 1, "task queued");

        usable.set(false);
        pending[0].run();

        check(ran.get() == 0, "task rejected after lifecycle changed");
    }

    private static final Runnable[] pending = new Runnable[1];

    private static void testExplicitInvalidation() {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        ServerAdapterRegistry.Binding binding = registry.bind(
                new Object(), Runnable::run, ignored -> true);

        long before = registry.generation();
        long after = registry.invalidate();

        check(binding != null, "binding exists");
        check(!binding.isValid(), "binding invalidated");
        check(!registry.isCurrent(binding), "binding no longer current");
        check(after > before, "invalidation advances generation");
        check(registry.submit(binding, () -> {
            throw new AssertionError("stale task executed");
        }) == ServerAdapterRegistry.SubmitResult.STALE_BINDING,
                "stale submission rejected");
    }

    private static void testRejectedExecutor() {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        ServerAdapterRegistry.Binding binding = registry.bind(
                new Object(),
                task -> {
                    throw new RejectedExecutionException("stopping");
                },
                ignored -> true);

        check(binding != null, "binding exists");
        check(registry.submit(binding, () -> {
        }) == ServerAdapterRegistry.SubmitResult.REJECTED,
                "executor rejection reported");
    }

    private static void testExplicitDispatcherRejection() {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        AtomicInteger ran = new AtomicInteger();

        ServerAdapterRegistry.Binding binding = registry.bindDispatched(
                new Object(),
                task -> {
                    throw new IllegalStateException("server stopping");
                },
                ignored -> true);

        check(binding != null, "explicit dispatcher binding created");

        ServerAdapterRegistry.SubmitResult result =
                registry.submit(binding, ran::incrementAndGet);

        check(result == ServerAdapterRegistry.SubmitResult.REJECTED,
                "explicit dispatcher runtime rejection reported");
        check(ran.get() == 0, "rejected dispatcher never runs task");
    }

    private static void testQueuedTaskRejectedAfterReplacement() {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        AtomicInteger oldTaskRan = new AtomicInteger();
        AtomicInteger newTaskRan = new AtomicInteger();

        ServerAdapterRegistry.TaskDispatcher delayed = task -> pending[0] = task;

        ServerAdapterRegistry.Binding old = registry.bindDispatched(
                new Object(), delayed, ignored -> true);

        check(old != null, "old explicit-dispatch binding created");

        ServerAdapterRegistry.SubmitResult result =
                registry.submit(old, oldTaskRan::incrementAndGet);

        check(result == ServerAdapterRegistry.SubmitResult.SUBMITTED,
                "old task accepted before replacement");
        check(pending[0] != null, "old task queued");

        ServerAdapterRegistry.Binding replacement = registry.bind(
                new Object(), Runnable::run, ignored -> true);

        check(replacement != null, "replacement binding created");
        check(!old.isValid(), "replacement invalidates old binding");
        check(registry.isCurrent(replacement),
                "replacement remains current");

        Runnable staleTask = pending[0];
        pending[0] = null;
        staleTask.run();

        check(oldTaskRan.get() == 0,
                "queued task from replaced binding never executes");
        check(registry.isCurrent(replacement),
                "stale task does not invalidate replacement");

        check(registry.submit(replacement, newTaskRan::incrementAndGet)
                        == ServerAdapterRegistry.SubmitResult.SUBMITTED,
                "replacement accepts task");
        check(newTaskRan.get() == 1,
                "replacement task executes");
    }

    private static void testUnusableBindingRejected() {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        ServerAdapterRegistry.Binding binding = registry.bind(
                new Object(), Runnable::run, ignored -> false);

        check(binding == null, "unusable server never published");
        check(registry.current() == null, "no active binding");
    }

    private static void testProbeFailureFailsClosed() {
        ServerAdapterRegistry registry = new ServerAdapterRegistry();
        ServerAdapterRegistry.Binding binding = registry.bind(
                new Object(),
                Runnable::run,
                ignored -> {
                    throw new Exception("probe failure");
                });

        check(binding == null, "probe exception prevents publication");
        check(registry.current() == null, "registry remains unbound");
    }

    public static void main(String[] args) {
        testBindAndDispatch();
        testReplacementInvalidatesOldBinding();
        testQueuedTaskRevalidates();
        testExplicitInvalidation();
        testRejectedExecutor();
        testExplicitDispatcherRejection();
        testQueuedTaskRejectedAfterReplacement();
        testUnusableBindingRejected();
        testProbeFailureFailsClosed();

        System.out.println(
                "[ServerAdapterRegistryTest] PASS assertions=" + assertions);
    }
}
