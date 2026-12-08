import java.io.IOException;
import java.nio.channels.SocketChannel;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;

public final class AgentShutdownLifecycleTest {
    private static int assertions;

    private static void check(boolean condition, String message) {
        assertions++;
        if (!condition) {
            throw new AssertionError(message);
        }
        System.out.println("[PASS] " + message);
    }

    private static void resetLifecycle() {
        BusAgent.agentStopping.set(false);
        BusAgent.activeBusChannel.set(null);
    }

    private static void testWorkerTermination() throws Exception {
        check(BusAgent.awaitWorkerTermination(null, 10L),
                "null worker is already terminated");

        check(!BusAgent.awaitWorkerTermination(Thread.currentThread(), 10L),
                "current thread is never joined");

        Thread completed = new Thread(() -> { }, "shutdown-test-completed");
        completed.start();
        completed.join();
        check(BusAgent.awaitWorkerTermination(completed, 10L),
                "completed worker reports terminated");

        CountDownLatch entered = new CountDownLatch(1);
        CountDownLatch release = new CountDownLatch(1);

        Thread blocked = new Thread(() -> {
            entered.countDown();
            try {
                release.await();
            } catch (InterruptedException expected) {
                Thread.currentThread().interrupt();
            }
        }, "shutdown-test-blocked");

        blocked.start();
        entered.await();

        check(!BusAgent.awaitWorkerTermination(blocked, 20L),
                "blocked worker reports timeout");

        release.countDown();
        blocked.join(1000L);

        check(!blocked.isAlive(), "released worker exits");
        check(BusAgent.awaitWorkerTermination(blocked, 20L),
                "released worker reports terminated");

        CountDownLatch interruptEntered = new CountDownLatch(1);
        CountDownLatch interruptRelease = new CountDownLatch(1);

        Thread interruptTarget = new Thread(() -> {
            interruptEntered.countDown();
            try {
                interruptRelease.await();
            } catch (InterruptedException expected) {
                Thread.currentThread().interrupt();
            }
        }, "shutdown-test-interrupt-target");

        interruptTarget.start();
        interruptEntered.await();

        AtomicBoolean interruptedPreserved = new AtomicBoolean(false);
        Thread waiter = new Thread(() -> {
            Thread.currentThread().interrupt();
            boolean result = BusAgent.awaitWorkerTermination(
                    interruptTarget, 1000L);
            interruptedPreserved.set(
                    !result && Thread.currentThread().isInterrupted());
        }, "shutdown-test-interrupted-waiter");

        waiter.start();
        waiter.join(1000L);
        interruptRelease.countDown();
        interruptTarget.join(1000L);

        check(!waiter.isAlive(), "interrupted waiter exits");
        check(interruptedPreserved.get(),
                "join interruption is preserved and reports incomplete");
    }

    private static void testSocketRegistration() throws Exception {
        resetLifecycle();

        SocketChannel first = SocketChannel.open();
        SocketChannel second = SocketChannel.open();

        try {
            check(BusAgent.registerBusChannel(first),
                    "first socket registration succeeds");
            check(BusAgent.activeBusChannel.get() == first,
                    "registered socket is published");

            boolean duplicateRejected = false;
            try {
                BusAgent.registerBusChannel(second);
            } catch (IOException expected) {
                duplicateRejected = true;
            }

            check(duplicateRejected,
                    "duplicate socket registration is rejected");
        } finally {
            BusAgent.activeBusChannel.compareAndSet(first, null);
            first.close();
            second.close();
        }

        resetLifecycle();

        SocketChannel rejected = SocketChannel.open();
        BusAgent.agentStopping.set(true);

        try {
            check(!BusAgent.registerBusChannel(rejected),
                    "socket registration is rejected after shutdown");
            check(BusAgent.activeBusChannel.get() == null,
                    "rejected socket is never published");
        } finally {
            rejected.close();
            resetLifecycle();
        }
    }

    private static void testRegistrationStopRace() throws Exception {
        final int rounds = 256;

        for (int i = 0; i < rounds; i++) {
            resetLifecycle();

            SocketChannel channel = SocketChannel.open();
            CountDownLatch start = new CountDownLatch(1);
            AtomicReference<Throwable> failure = new AtomicReference<>();
            AtomicBoolean accepted = new AtomicBoolean(false);

            Thread registrar = new Thread(() -> {
                try {
                    start.await();
                    boolean result = BusAgent.registerBusChannel(channel);
                    accepted.set(result);

                    // A rejected registration returns from runBus inside
                    // try-with-resources, so model caller-side closure.
                    if (!result) {
                        channel.close();
                    }
                } catch (Throwable error) {
                    failure.compareAndSet(null, error);
                }
            }, "shutdown-race-register-" + i);

            Thread stopper = new Thread(() -> {
                try {
                    start.await();
                    BusAgent.agentStopping.set(true);

                    SocketChannel registered =
                            BusAgent.activeBusChannel.getAndSet(null);

                    if (registered != null) {
                        registered.close();
                    }
                } catch (Throwable error) {
                    failure.compareAndSet(null, error);
                }
            }, "shutdown-race-stop-" + i);

            registrar.start();
            stopper.start();
            start.countDown();

            registrar.join(2000L);
            stopper.join(2000L);

            try {
                check(!registrar.isAlive() && !stopper.isAlive(),
                        "race workers terminate round " + i);

                Throwable error = failure.get();
                if (error != null) {
                    throw new AssertionError(
                            "registration-stop race failed at round " + i,
                            error);
                }

                check(!channel.isOpen(),
                        "racing socket is closed round " + i);
                check(BusAgent.activeBusChannel.get() == null,
                        "no active socket reference remains round " + i);
            } finally {
                channel.close();
                BusAgent.activeBusChannel.set(null);
                BusAgent.agentStopping.set(false);
            }
        }

        System.out.println("[PASS] registration-stop race rounds=" + rounds);
    }

    public static void main(String[] args) throws Exception {
        testWorkerTermination();
        testSocketRegistration();
        testRegistrationStopRace();

        System.out.println(
                "[AgentShutdownLifecycleTest] PASS assertions=" + assertions);
    }
}
