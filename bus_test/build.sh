#!/usr/bin/env bash
set -euo pipefail

# Pin the Agent build to JDK 21. --release 21 alone does not pin
# the compiler implementation or the JAR tool.
if [[ -z "${JAVA_HOME:-}" ]]; then
    echo "JAVA_HOME must point to a JDK 21 installation." >&2
    exit 1
fi

JAVA_HOME="$(cd -- "$JAVA_HOME" && pwd -P)"
export JAVA_HOME
export PATH="$JAVA_HOME/bin:$PATH"

for tool in java javac jar; do
    if [[ ! -x "$JAVA_HOME/bin/$tool" ]]; then
        echo "Missing JDK tool: $JAVA_HOME/bin/$tool" >&2
        exit 1
    fi
done

JAVA_VERSION="$("$JAVA_HOME/bin/java" -version 2>&1 | head -1)"
JAVAC_VERSION="$("$JAVA_HOME/bin/javac" -version 2>&1)"
JAR_VERSION="$("$JAVA_HOME/bin/jar" --version 2>&1)"

if [[ "$JAVA_VERSION" != *'version "21.'* ||
      "$JAVAC_VERSION" != 'javac 21.'* ||
      "$JAR_VERSION" != 'jar 21.'* ]]; then
    echo "Agent build requires JDK 21." >&2
    printf 'java: %s\\njavac: %s\\njar: %s\\n' \\
        "$JAVA_VERSION" "$JAVAC_VERSION" "$JAR_VERSION" >&2
    exit 1
fi


echo "Pinned Agent toolchain: $JAVA_VERSION"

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
    "$SCRIPT_DIR/PlayerMirrorCleanupCoordinator.java"
    "$SCRIPT_DIR/MonsterSequenceTracker.java"
    "$SCRIPT_DIR/AttackRequestTracker.java"
    "$SCRIPT_DIR/ServerAdapterRegistry.java"
    "$SCRIPT_DIR/FabricServerAdapter.java"
    "$SCRIPT_DIR/NeoForgeServerAdapter.java"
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
    "$SCRIPT_DIR/PlayerMirrorLifecycleTest.java"
    "$SCRIPT_DIR/AttackRequestTrackerTest.java"
    "$SCRIPT_DIR/ServerAdapterRegistryTest.java"
    "$SCRIPT_DIR/ServerAdapterIntegrationTest.java"
    "$SCRIPT_DIR/AgentShutdownLifecycleTest.java"
    "$SCRIPT_DIR/net/fabricmc/loader/api/MappingResolver.java"
    "$SCRIPT_DIR/net/fabricmc/loader/api/FabricLoader.java"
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
java -cp "$CP" PlayerMirrorLifecycleTest
java -cp "$CP" AttackRequestTrackerTest
java -cp "$CP" ServerAdapterRegistryTest
java -cp "$CP" ServerAdapterIntegrationTest
java -cp "$CP" AgentShutdownLifecycleTest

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
