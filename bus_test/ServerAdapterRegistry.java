import java.util.Objects;
import java.util.concurrent.Executor;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Loader-neutral registry for an IntegratedServer instance.
 *
 * This class deliberately does not know Minecraft classes. Loader adapters
 * provide a verified server instance, its Executor, and a lifecycle probe.
 */
public final class ServerAdapterRegistry {
    public enum State {
        UNBOUND,
        ACTIVE,
        INVALIDATED
    }

    public enum SubmitResult {
        SUBMITTED,
        STALE_BINDING,
        INVALID_BINDING,
        REJECTED
    }

    @FunctionalInterface
    public interface LifecycleProbe {
        boolean isUsable(Object server) throws Exception;
    }

    @FunctionalInterface
    public interface TaskDispatcher {
        void dispatch(Runnable task);
    }

    public static final class Binding {
        private final Object server;
        private final TaskDispatcher dispatcher;
        private final LifecycleProbe probe;
        private final long generation;
        private volatile boolean valid = true;

        private Binding(
                Object server,
                TaskDispatcher dispatcher,
                LifecycleProbe probe,
                long generation) {
            this.server = server;
            this.dispatcher = dispatcher;
            this.probe = probe;
            this.generation = generation;
        }

        public Object server() {
            return server;
        }

        public long generation() {
            return generation;
        }

        public boolean isValid() {
            return valid;
        }
    }

    private final AtomicLong generations = new AtomicLong();
    private volatile Binding current;

    public synchronized Binding bind(
            Object server,
            Executor executor,
            LifecycleProbe probe) {
        Objects.requireNonNull(executor, "executor");
        return bindDispatched(server, executor::execute, probe);
    }

    public synchronized Binding bindDispatched(
            Object server,
            TaskDispatcher dispatcher,
            LifecycleProbe probe) {
        Objects.requireNonNull(server, "server");
        Objects.requireNonNull(dispatcher, "dispatcher");
        Objects.requireNonNull(probe, "probe");

        Binding previous = current;
        if (previous != null) {
            previous.valid = false;
        }

        long generation = generations.incrementAndGet();
        Binding next = new Binding(server, dispatcher, probe, generation);

        try {
            if (!probe.isUsable(server)) {
                next.valid = false;
                current = null;
                return null;
            }
        } catch (Exception failure) {
            next.valid = false;
            current = null;
            return null;
        }

        current = next;
        return next;
    }

    public synchronized long invalidate() {
        Binding previous = current;
        current = null;

        if (previous != null) {
            previous.valid = false;
        }

        return generations.incrementAndGet();
    }

    public Binding current() {
        return current;
    }

    public boolean isCurrent(Binding binding) {
        return binding != null
                && binding.valid
                && current == binding
                && binding.generation == generations.get();
    }

    public boolean isUsable(Binding binding) {
        if (!isCurrent(binding)) {
            return false;
        }

        try {
            return binding.probe.isUsable(binding.server)
                    && isCurrent(binding);
        } catch (Exception failure) {
            return false;
        }
    }

    /**
     * The executor may run inline. SUBMITTED means accepted by the Executor,
     * not necessarily queued asynchronously and not proof of task success.
     */
    public SubmitResult submit(Binding binding, Runnable task) {
        Objects.requireNonNull(task, "task");

        if (!isCurrent(binding)) {
            return SubmitResult.STALE_BINDING;
        }

        if (!isUsable(binding)) {
            return SubmitResult.INVALID_BINDING;
        }

        try {
            binding.dispatcher.dispatch(() -> {
                // Revalidate after dispatch, on the destination thread.
                if (!isUsable(binding)) {
                    return;
                }
                task.run();
            });
            return SubmitResult.SUBMITTED;
        } catch (RejectedExecutionException rejected) {
            return SubmitResult.REJECTED;
        } catch (RuntimeException failure) {
            return SubmitResult.REJECTED;
        }
    }

    public long generation() {
        return generations.get();
    }

    public State state() {
        Binding binding = current;
        if (binding == null) {
            return generations.get() == 0 ? State.UNBOUND : State.INVALIDATED;
        }
        return isUsable(binding) ? State.ACTIVE : State.INVALIDATED;
    }
}
