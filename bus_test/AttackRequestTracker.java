import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Objects;

/**
 * Tracks irreversible attack requests.
 *
 * This class does not execute damage. It only provides request deduplication,
 * generation isolation, and completed-result replay.
 */
final class AttackRequestTracker {
    static final int DEFAULT_CAPACITY = 4096;

    enum Decision {
        NEW,
        IN_FLIGHT,
        REPLAY,
        STALE_GENERATION,
        INVALID,
        CAPACITY
    }

    static final class Result {
        final boolean accepted;
        final String code;
        final double appliedDamage;

        Result(boolean accepted, String code, double appliedDamage) {
            if (code == null || code.isBlank()) {
                throw new IllegalArgumentException("empty result code");
            }
            if (!Double.isFinite(appliedDamage) || appliedDamage < 0.0) {
                throw new IllegalArgumentException("invalid applied damage");
            }
            if (!accepted && appliedDamage != 0.0) {
                throw new IllegalArgumentException(
                        "rejected result cannot report applied damage");
            }

            this.accepted = accepted;
            this.code = code;
            this.appliedDamage = appliedDamage;
        }
    }

    static final class Outcome {
        final Decision decision;
        final Result result;

        Outcome(Decision decision, Result result) {
            this.decision = decision;
            this.result = result;
        }
    }

    private static final class Entry {
        final long generation;
        Result result;

        Entry(long generation) {
            this.generation = generation;
        }
    }

    private final int capacity;
    private final LinkedHashMap<String, Entry> entries =
            new LinkedHashMap<>(16, 0.75f, true);

    private long activeGeneration = -1L;

    AttackRequestTracker() {
        this(DEFAULT_CAPACITY);
    }

    AttackRequestTracker(int capacity) {
        if (capacity < 1) {
            throw new IllegalArgumentException("capacity must be positive");
        }
        this.capacity = capacity;
    }

    synchronized void activateGeneration(long generation) {
        if (generation <= 0L) {
            throw new IllegalArgumentException("generation must be positive");
        }
        if (activeGeneration != generation) {
            activeGeneration = generation;
            entries.clear();
        }
    }

    synchronized void disconnect() {
        activeGeneration = -1L;
        entries.clear();
    }

    synchronized Outcome begin(long generation, String requestId) {
        if (generation <= 0L || requestId == null || requestId.isBlank()
                || requestId.length() > 64) {
            return new Outcome(Decision.INVALID, null);
        }

        if (generation != activeGeneration) {
            return new Outcome(Decision.STALE_GENERATION, null);
        }

        Entry existing = entries.get(requestId);
        if (existing != null) {
            if (existing.generation != generation) {
                return new Outcome(Decision.STALE_GENERATION, null);
            }
            return existing.result == null
                    ? new Outcome(Decision.IN_FLIGHT, null)
                    : new Outcome(Decision.REPLAY, existing.result);
        }

        if (entries.size() >= capacity) {
            return new Outcome(Decision.CAPACITY, null);
        }

        entries.put(requestId, new Entry(generation));
        return new Outcome(Decision.NEW, null);
    }

    synchronized boolean complete(
            long generation,
            String requestId,
            Result result) {
        Objects.requireNonNull(result, "result");

        if (generation != activeGeneration
                || requestId == null
                || requestId.isBlank()) {
            return false;
        }

        Entry entry = entries.get(requestId);
        if (entry == null || entry.generation != generation
                || entry.result != null) {
            return false;
        }

        entry.result = result;
        return true;
    }

    synchronized int size() {
        return entries.size();
    }
}
