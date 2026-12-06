#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
BUILD_DIR="$(mktemp -d "$SCRIPT_DIR/.agent-build.XXXXXX")"
trap 'rm -rf "$BUILD_DIR"' EXIT

CLASSES="$BUILD_DIR/classes"
TEST_CLASSES="$BUILD_DIR/test-classes"
mkdir -p "$CLASSES" "$TEST_CLASSES"

PRODUCTION_SOURCES=(
    "$SCRIPT_DIR/BusAgent.java"
    "$SCRIPT_DIR/EntitySync.java"
    "$SCRIPT_DIR/LoaderDetector.java"
    "$SCRIPT_DIR/MonsterCleanupCoordinator.java"
    "$SCRIPT_DIR/MonsterSequenceTracker.java"
    "$SCRIPT_DIR/MonsterSync.java"
    "$SCRIPT_DIR/StrictJson.java"
)

echo "===== Compile Agent classes ====="
javac --release 21 -d "$CLASSES" "${PRODUCTION_SOURCES[@]}"

echo
echo "===== Compile Java tests ====="
TEST_SOURCES=(
    "$SCRIPT_DIR/LoaderDetectorTest.java"
    "$SCRIPT_DIR/MonsterSequenceTrackerTest.java"
    "$SCRIPT_DIR/StrictJsonTest.java"
    "$SCRIPT_DIR/MonsterAckFaultInjectionTest.java"
    "$SCRIPT_DIR/MonsterCleanupLifecycleTest.java"
)

echo "Validating test source list"
for source in "${TEST_SOURCES[@]}"; do
    if [[ ! -f "$source" ]]; then
        echo "Missing Java test source: $source" >&2
        exit 1
    fi
done

javac --release 21 -cp "$CLASSES" -d "$TEST_CLASSES" "${TEST_SOURCES[@]}"

echo
echo "===== Run Java tests ====="
CP="$TEST_CLASSES:$CLASSES"
java -cp "$CP" LoaderDetectorTest
java -cp "$CP" MonsterSequenceTrackerTest
java -cp "$CP" StrictJsonTest
java -cp "$CP" MonsterAckFaultInjectionTest
java -cp "$CP" MonsterCleanupLifecycleTest

echo
echo "===== Package Agent JAR ====="
jar cfm "$BUILD_DIR/bus-agent.jar" \
    "$SCRIPT_DIR/manifest.txt" \
    -C "$CLASSES" .

# Stage in the destination directory, then atomically replace the artifact.
STAGED_JAR="$SCRIPT_DIR/.bus-agent.jar.tmp.$$"
trap 'rm -rf "$BUILD_DIR"; rm -f "$STAGED_JAR"' EXIT
cp "$BUILD_DIR/bus-agent.jar" "$STAGED_JAR"
mv -f "$STAGED_JAR" "$SCRIPT_DIR/bus-agent.jar"

echo "Agent build and tests: PASS"
echo "Artifact: $SCRIPT_DIR/bus-agent.jar"
