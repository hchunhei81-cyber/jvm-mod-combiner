final class AttackRequestTrackerTest {
    private static int assertions;

    private static void check(boolean condition, String message) {
        assertions++;
        if (!condition) {
            throw new AssertionError(message);
        }
    }

    private static void expect(
            AttackRequestTracker tracker,
            long generation,
            String id,
            AttackRequestTracker.Decision expected) {
        AttackRequestTracker.Outcome outcome = tracker.begin(generation, id);
        check(outcome.decision == expected,
                "expected " + expected + ", got " + outcome.decision);
    }

    public static void main(String[] args) {
        AttackRequestTracker tracker = new AttackRequestTracker(8);
        AttackRequestTracker.Result success =
                new AttackRequestTracker.Result(true, "applied", 3.5);
        AttackRequestTracker.Result rejected =
                new AttackRequestTracker.Result(false, "out_of_range", 0.0);

        tracker.activateGeneration(1);

        expect(tracker, 1, "req-1", AttackRequestTracker.Decision.NEW);
        expect(tracker, 1, "req-1", AttackRequestTracker.Decision.IN_FLIGHT);

        check(tracker.complete(1, "req-1", success),
                "first completion must succeed");
        check(!tracker.complete(1, "req-1", success),
                "second completion must fail");

        AttackRequestTracker.Outcome replay = tracker.begin(1, "req-1");
        check(replay.decision == AttackRequestTracker.Decision.REPLAY,
                "completed request must replay");
        check(replay.result == success,
                "replay must return the cached result");

        expect(tracker, 1, "req-2", AttackRequestTracker.Decision.NEW);
        check(tracker.complete(1, "req-2", rejected),
                "rejection result must be cacheable");
        check(tracker.begin(1, "req-2").result == rejected,
                "rejection must replay without re-execution");

        expect(tracker, 2, "req-1",
                AttackRequestTracker.Decision.STALE_GENERATION);

        tracker.activateGeneration(2);
        expect(tracker, 1, "req-3",
                AttackRequestTracker.Decision.STALE_GENERATION);
        expect(tracker, 2, "req-1", AttackRequestTracker.Decision.NEW);

        check(!tracker.complete(1, "req-1", success),
                "old generation cannot complete a new request");

        expect(tracker, 2, "", AttackRequestTracker.Decision.INVALID);
        expect(tracker, 2, "x".repeat(65),
                AttackRequestTracker.Decision.INVALID);

        tracker.disconnect();
        expect(tracker, 2, "req-1",
                AttackRequestTracker.Decision.STALE_GENERATION);

        tracker.activateGeneration(3);
        expect(tracker, 3, "req-a", AttackRequestTracker.Decision.NEW);
        expect(tracker, 3, "req-b", AttackRequestTracker.Decision.NEW);
        expect(tracker, 3, "req-c", AttackRequestTracker.Decision.NEW);
        expect(tracker, 3, "req-d", AttackRequestTracker.Decision.NEW);
        expect(tracker, 3, "req-e", AttackRequestTracker.Decision.NEW);
        expect(tracker, 3, "req-f", AttackRequestTracker.Decision.NEW);
        expect(tracker, 3, "req-g", AttackRequestTracker.Decision.NEW);
        expect(tracker, 3, "req-h", AttackRequestTracker.Decision.NEW);
        expect(tracker, 3, "req-i", AttackRequestTracker.Decision.CAPACITY);

        boolean invalidDamageRejected = false;
        try {
            new AttackRequestTracker.Result(true, "bad", Double.NaN);
        } catch (IllegalArgumentException expected) {
            invalidDamageRejected = true;
        }
        check(invalidDamageRejected, "NaN damage must be rejected");

        boolean rejectedDamageRejected = false;
        try {
            new AttackRequestTracker.Result(false, "rejected", 1.0);
        } catch (IllegalArgumentException expected) {
            rejectedDamageRejected = true;
        }
        check(rejectedDamageRejected,
                "rejected result cannot claim applied damage");

        System.out.println(
                "[AttackRequestTrackerTest] PASS assertions=" + assertions);
    }
}
