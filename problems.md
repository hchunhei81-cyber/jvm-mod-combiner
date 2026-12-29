# JVM Mod Combiner — Problems & Solutions

> This document records the major technical problems encountered during the development of JVM Mod Combiner, including their symptoms, root causes, attempted solutions, workarounds, and current status.
>
> The project involves launching and investigating different Minecraft mod loaders through a Rust-based JVM orchestration layer.
>
> Some problems have been resolved, some have only been worked around, and others remain under investigation. Each section distinguishes verified results from unconfirmed explanations.

**Project status (2026-12-15):** Experimental prototype; general cross-loader interoperability is not implemented. Existing verified milestones include loader startup experiments, the original TCP routing prototype, and one-way player-mirror PoC. Current uncommitted Fusion source replaces that bus with a private macOS UDS authenticated against parent-authorized process identity, adds Agent HELLO v2 and NeoForge generation/manifest checks, and prepares immutable hash-verified mod generations. Targeted Rust tests and Java source compilation pass; the packaged JAR was not rebuilt from current source, and no live Fusion/Minecraft session was tested. Control UDS remains read-only; window mutation and live recovery remain unverified.

---

# 1. Fabric 1.21.4 Startup Problems

## 1.1 Missing ASM and Sponge Mixin Dependencies

<badge color="success">Resolved</badge>

**Symptoms**

Fabric initialization failed with `ClassNotFoundException` while attempting to load `KnotClient` and its supporting classes.

**Root cause**

The manually constructed Rust classpath did not contain all the low-level bytecode manipulation libraries required by Fabric.

Important dependencies included:

- ASM
- ASM Tree
- ASM Analysis
- ASM Commons
- ASM Util
- Sponge Mixin

**Solution**

Extended the classpath construction logic to include the required ASM components and Sponge Mixin.

The dependencies were located in the local Minecraft libraries directory and copied or referenced from the sandbox environment.

ASM 9.9.1 was used in one of the dependency configurations during this investigation. The exact version must remain compatible with the selected loader.

**Verification**

Fabric successfully passed the earlier missing-class stage and proceeded to the KnotClient initialization pipeline.

---

## 1.2 `No game providers present on the class path`

<badge color="success">Resolved</badge>

**Symptoms**

Fabric failed to initialize because it could not locate a valid Minecraft game provider.

Typical error:

```text
No game providers present on the class path
```

**Root cause**

The manually launched environment did not correctly identify the Minecraft game JAR.

Additionally, Fabric's classpath isolation mechanism prevented the game classes from being discovered through the expected classpath configuration.

**Solution**

Explicitly supplied the game JAR location and adjusted Fabric's classpath isolation configuration.

Relevant JVM properties:

```text
-Dfabric.gameJarPath=/path/to/minecraft-client.jar
-Dfabric.debug.disableClassPathIsolation=true
-Dfabric.gameVersion=1.21.4
```

The actual game JAR path must be resolved dynamically from the local Minecraft installation.

**Verification**

Fabric recognized the Minecraft game provider and proceeded to launch the client.

---

## 1.3 Classpath Conflicts Caused by Copying the Entire Libraries Directory

<badge color="success">Improved</badge>

**Symptoms**

Errors included:

```text
NoSuchMethodError
ClassNotFoundException
```

Some failures involved libraries such as Authlib, DataFixerUpper, and LWJGL.

**Root cause**

Initially, copying the entire Minecraft `libraries` directory into the classpath introduced multiple versions of the same dependency.

A JAR being present does not necessarily mean it is the correct version for the current Minecraft installation.

**Solution**

Implemented a Rust-side `resolve_classpath()` routine that reads the Minecraft version manifest.

The resolver:

1. Parses the Minecraft version JSON.
2. Reads individual library declarations.
3. Evaluates operating-system rules.
4. Filters libraries according to the current platform and architecture.
5. Resolves the required JAR paths.
6. Includes the appropriate native classifiers.

For the Apple Silicon test environment, relevant rules include:

```text
macOS
arm64
natives-macos-arm64
natives-macos
```

**Verification**

The launcher successfully resolved the required dependencies from Minecraft 1.21.4 metadata.

One recorded dependency-resolution run resolved 32 of 77 declared libraries before subsequent classpath construction.

Further work is still needed to make dependency resolution fully portable and comprehensive.

---

## 1.4 LWJGL Native Library Loading Failure

<badge color="success">Resolved in tested macOS configuration</badge>

**Symptoms**

Typical errors:

```text
Failed to locate library: liblwjgl.dylib
```

or:

```text
MemoryUtil initialization failed
```

**Root cause**

The LWJGL Java libraries were available, but their platform-specific native binaries were not correctly extracted or located.

**Solution**

Downloaded and extracted the appropriate LWJGL macOS ARM64 native libraries into a dedicated directory.

Configured:

```text
-Djava.library.path=/path/to/natives
```

**Verification**

The Minecraft client successfully initialized its graphics and sound subsystems in the tested environment.

---

## 1.5 Missing Netty Dependency at Runtime

<badge color="warning">Requires further verification</badge>

**Symptoms**

A Fabric launch reached the KnotClient initialization stage but subsequently encountered:

```text
NoClassDefFoundError:
io/netty/util/ResourceLeakDetector$Level
```

**Root cause**

The immediate failure indicated that the runtime could not resolve the required Netty class.

Although Guava had been downloaded and verified, Guava was unrelated to the missing Netty class.

This demonstrated that successfully resolving one dependency does not guarantee that the complete runtime dependency graph is available.

**Investigation**

The following checks were performed:

- Verified the downloaded Guava JAR.
- Confirmed that the expected Guava class existed inside the archive.
- Inspected the manually assembled classpath.
- Identified the missing Netty class as a separate dependency-resolution issue.

**Current status**

The Netty classpath issue requires verification against the exact Minecraft version metadata and actual runtime classpath.

The fix must ensure that the correct Netty JAR, rather than an arbitrary version, is selected.

---

# 2. NeoForge 1.21.1 Startup Problems — ModLauncher 11

This section records the earlier NeoForge 1.21.1 investigation. The current Rust launcher source is configured for NeoForge 21.4.161 / Minecraft 1.21.4; that newer configuration is a separate verification target.

## 2.1 `ModLauncher null starting` and NullPointerException

<badge color="success">Resolved / bypassed</badge>

**Symptoms**

BootstrapLauncher failed during ModLauncher initialization.

A representative failure involved:

```text
TypesafeMap.putIfAbsent
NullPointerException
```

The startup logs also showed:

```text
ModLauncher null starting
```

**Root cause**

The initial investigation focused on ModLauncher version metadata and manifest attributes.

When ModLauncher is loaded as a JPMS module, its runtime metadata lookup does not necessarily behave like ordinary classpath-based JAR loading.

Consequently, `getImplementationVersion()` can return `null` if the expected metadata is unavailable through the actual loading path.

The exact failure also depends on the selected ModLauncher and BootstrapLauncher versions.

**Solution / workaround**

Rather than relying on rewriting the original JAR manifest, the launcher was reworked to construct the expected module and legacy classpaths.

Important components included:

- `--module-path`
- `-DlegacyClassPath`
- BootstrapLauncher dependencies
- SecureJarHandler dependencies
- Correct JVM argument ordering

This approach was more reliable than attempting to solve the problem through manifest modification alone.

**Verification**

NeoForge 1.21.1 successfully progressed through the earlier ModLauncher initialization failure and reached the Minecraft client startup process.

---

## 2.2 `ServiceConfigurationError` and Early Window Initialization

<badge color="success">Workaround verified</badge>

**Symptoms**

The early loading window crashed with an error resembling:

```text
ServiceConfigurationError:
Unable to get public no-arg constructor
```

The failure involved:

```text
EarlyProgressVisualization
```

**Root cause**

The early window service initialization path was incompatible with the tested manually constructed launch environment.

The exact interaction between service discovery and the early window implementation was not fully isolated.

**Workaround**

Modified:

```text
config/fml.toml
```

Set:

```toml
earlyWindowControl = false
```

**Verification**

Disabling early window control allowed the startup process to bypass the specific failure.

This is a workaround, not a general solution for every early-window initialization problem.

---

## 2.3 `NoSuchElementException` and Missing Client Classes

<badge color="success">Resolved in tested configuration</badge>

**Symptoms**

The NeoForge client process failed with missing-class errors or exceptions during startup.

**Root cause**

The supplied `unix_args.txt` was not sufficient for the manually constructed client environment.

Some client-side dependencies were missing from the effective legacy classpath.

Examples investigated included:

- ICU4J
- Text-to-speech libraries
- LWJGL components

Java's module encapsulation also restricted some reflective access paths.

**Solution**

Used Python scripts to inspect the installed libraries and append the missing dependencies to the effective legacy classpath.

Additional JVM module-access options were introduced where required.

Example:

```text
--add-opens
--add-exports
```

For macOS, the following option was also required:

```text
-XstartOnFirstThread
```

This addresses the platform-specific requirement for creating the GLFW window on the first application thread.

**Verification**

NeoForge 1.21.1 successfully reached the Minecraft client environment in the tested configuration.

---

# 3. Forge 1.16.5 Startup Problems — ModLauncher 8

> This version was investigated but was not successfully brought to a working client state. The following records describe the attempted solutions and unresolved causes.

## 3.1 Official Installer JAR Splitter Hash Mismatch

<badge color="danger">Unresolved for native macOS installation</badge>

**Symptoms**

The official installer failed during its JAR splitting stage.

Representative output:

```text
Expected: xxx
Actual: xxx
```

The hash verification failure prevented the installer from completing.

**Investigation**

Several possibilities were considered, including differences in compression behavior between the macOS environment and the installer dependencies.

The suspected interaction with the system zlib implementation was not conclusively established.

**Attempts**

- Switched to Java 8u312.
- Tested Forge 36.2.42.
- Repeated the installation process.

These attempts did not resolve the failure.

**Workaround**

Ran the official installer in a Windows virtual machine.

The generated files, including:

```text
srg.jar
extra.jar
```

were copied back to macOS.

This allowed the investigation to proceed without relying on the failing native macOS installation step.

---

## 3.2 Missing `fmlloader` and `FMLClientLaunchHandler`

<badge color="danger">Unresolved</badge>

**Symptoms**

The launch process failed with:

```text
Cannot find launch target fmlclient
```

**Root cause**

Forge 1.16.5 uses an older launch architecture.

The required FML client launch classes were not available through the initially assembled dependency paths.

Attempts to locate a standalone artifact resembling:

```text
fmlloader-1.16.5-36.2.42.jar
```

were unsuccessful.

The inspected `universal.jar` and `client.jar` did not provide the required launch class.

**Attempted workaround**

Tried substituting a newer FML implementation found in a local Prism Launcher installation.

**Final failure**

The newer ModLauncher environment could not correctly recognize the older FML service implementation.

The process eventually failed with:

```text
Invalid Services found fml
```

**Conclusion**

Forge 1.16.5 requires a version-specific launch pipeline. Substituting newer FML or ModLauncher components is not a reliable compatibility strategy.

---

# 4. Forge 1.21.4 Startup Problems — ModLauncher 10.2.4

> **Updated status:** Forge 1.21.4 has now achieved experimental startup success in the project. The issues below document the earlier failures and the investigation that led to the working configuration.

## 4.1 ModLauncher JAR Discovery Failure

<badge color="success">Overcome in experimental startup</badge>

**Symptoms**

The launcher reported:

```text
ERROR: ModLauncher JAR not found
```

**Root cause**

The Rust launcher expected a particular JAR location and filename, but the local installation contained differently named or duplicated ModLauncher artifacts.

**Investigation**

Inspected the actual library directory and verified the expected artifact paths.

The launcher path-construction logic was adjusted to match the installed dependency layout.

**Result**

The ModLauncher JAR discovery problem was overcome in the later experimental startup configuration.

---

## 4.2 Missing Dependencies on the Module Path

<badge color="success">Overcome in experimental startup</badge>

**Symptoms**

The JVM reported missing module-path dependencies involving components such as:

- SecureModules
- ForgeSPI
- FMLLoader
- Bootstrap API
- ASM

**Root cause**

A JAR existing on disk does not mean that the JVM can resolve it as a JPMS module.

Classpath and module-path entries serve different purposes.

The initial configuration did not consistently reproduce the module layout expected by the Forge bootstrap process.

**Investigation**

Used tools such as:

```bash
jar --describe-module --file dependency.jar
```

and:

```bash
javap -classpath dependency.jar -p some.package.SomeClass
```

Inspected the module descriptors, dependency paths, and duplicate entries.

**Result**

The module-path construction was revised, and the Forge 1.21.4 startup experiment subsequently progressed successfully.

---

## 4.3 Bootstrap Service Discovery Failure

<badge color="success">Overcome in experimental startup; implementation details remain version-specific</badge>

**Symptoms**

The expected service descriptor was initially missing:

```text
META-INF/services/net.minecraftforge.bootstrap.api.BootstrapEntryPoint
```

**Root cause**

The initial investigation found a mismatch between the expected service interface, implementation classes, and service registration mechanism.

However, the missing descriptor alone did not establish the complete root cause.

**Attempts**

- Inspected the JAR module descriptors.
- Inspected service registration files.
- Tested injecting a service descriptor into a processed ModLauncher JAR.

**Result**

The bootstrap configuration was revised sufficiently for the later Forge startup experiment.

Manual service descriptor injection should not be treated as a universal solution; the actual service provider mechanism must match the Forge version.

---

## 4.4 Bootstrap JAR Injection Did Not Initially Solve Startup

<badge color="success">Overcome in later configuration</badge>

**Symptoms**

Even after the bootstrap JAR was injected at the beginning of the classpath, the launcher continued to report errors resembling:

```text
ModLauncher JAR not found
forge-client JAR missing
```

**Root cause**

Successful classpath insertion does not guarantee:

- Correct file discovery.
- Correct module resolution.
- Correct service loading.
- Correct bootstrap entry-point selection.

These are separate stages of the Java launch process.

**Investigation**

Adjusted classpath ordering, removed duplicate dependency entries, and revised Rust-side JVM argument construction.

**Current status**

Forge 1.21.4 has experimentally reached the early loading stage.

Further testing is required to establish full client startup and stable gameplay.

---

## 4.5 Duplicate ModLauncher Modules and `UnionFileSystemProvider`

<badge color="warning">Requires further verification</badge>

**Symptoms**

The Forge investigation encountered duplicate ModLauncher-related artifacts and module-resolution conflicts.

One reported conflict involved:

```text
UnionFileSystemProvider
```

**Root cause**

Multiple dependency versions or duplicate module entries can cause the JVM to resolve conflicting implementations or encounter module-layer initialization failures.

The presence of similarly named JARs in the library directory made it important to distinguish between the actual selected artifact and unused alternatives.

**Investigation**

- Inspected ModLauncher 10.2.4.
- Checked the launcher constructor and bytecode with `javap`.
- Inspected module-path construction.
- Checked for duplicate ModLauncher entries.
- Compared the expected module layout against the local Forge installation.

**Current status**

The later Forge 1.21.4 startup experiment succeeded, but the dependency-selection logic should still be hardened against duplicate modules.

---

# 5. Rust, JNI, and JVM Integration Problems

## 5.1 JNI 0.22 API Changes

<badge color="success">Resolved</badge>

**Symptoms**

The Rust JNI integration produced numerous compilation errors after moving to JNI crate version 0.22.

**Root cause**

The JNI crate API changed substantially compared with earlier versions.

Several APIs, string conversion patterns, and object construction methods no longer matched the previous implementation.

**Solution**

Updated the Rust integration to use the new API patterns.

Important components include:

```rust
InitArgsBuilder
JNIVersion::V1_8
jni_str!
jni_sig!
```

The required `invocation` feature was also enabled.

For example, `JObjectArray` construction requires the appropriate object initialization arguments, including:

```rust
JObject::null()
```

where applicable.

**Verification**

Rust successfully launches an embedded JVM and invokes Java methods through JNI.

---

## 5.2 Java Module Encapsulation and `InaccessibleObjectException`

<badge color="success">Workaround implemented</badge>

**Symptoms**

Java 17 and Java 21 environments produced errors such as:

```text
InaccessibleObjectException
```

Some failures involved:

```text
sun.security.util
java.util.jar
```

**Root cause**

The Java Platform Module System restricts reflective access to internal packages.

Older libraries and launchers may assume unrestricted access to these APIs.

**Solution / workaround**

Added the required module-access arguments to the JVM launch configuration.

Examples:

```text
--add-exports java.base/sun.security.util=ALL-UNNAMED
--add-opens java.base/java.util.jar=ALL-UNNAMED
```

Additional packages must be opened only when required by the selected loader and dependency versions.

**Remaining concern**

Excessive use of `--add-opens` and `--add-exports` can conceal deeper compatibility problems. The long-term objective is to minimize these flags and use version-appropriate launch configurations.

---

## 5.3 `UnsupportedClassVersionError` from Library Scanning

<badge color="success">Filtering workaround implemented</badge>

**Symptoms**

The JVM reported:

```text
UnsupportedClassVersionError
```

Examples of encountered class-file major versions included:

```text
60.0
61.0
69.0
```

**Root cause**

The local Minecraft libraries directory contained multiple generations of Java dependencies and mod-loader components.

Broad directory scanning could accidentally include classes compiled for a newer Java runtime.

For example:

| Class-file major version | Java version |
|---|---|
| 52 | Java 8 |
| 60 | Java 16 |
| 61 | Java 17 |
| 65 | Java 21 |
| 69 | Java 25 |

The exact compatibility requirement depends on the Minecraft and loader versions being launched.

**Solution / workaround**

Implemented Python-based JAR inspection that reads class-file headers and filters out incompatible classes where the legacy environment requires an older Java version.

**Remaining concern**

Filtering class files is not a substitute for dependency resolution.

The preferred approach is to select the correct version of each dependency before constructing the classpath.

---

## 5.4 JVM Argument Ordering

<badge color="success">Resolved in tested launch configurations</badge>

**Symptoms**

Some JVM properties and module arguments were not interpreted as expected during the launch process.

**Root cause**

JVM options, system properties, classpath arguments, and application arguments must appear in the correct positions.

For example, JVM options placed after the main class are interpreted as application arguments rather than JVM configuration.

**Solution**

Revised the Rust launch command construction to keep JVM options before the application entry point.

This includes:

- `-D` system properties.
- `-X` runtime options.
- `--add-opens`.
- `--add-exports`.
- `--module-path`.
- Classpath arguments.

**Verification**

The tested Fabric and NeoForge launch configurations progressed beyond the earlier argument-ordering failures.

---

# 6. Rust DataBus and IPC Problems

## 6.1 DataBus Connection Refused

<badge color="success">Resolved</badge>

**Symptoms**

Java Agents reported:

```text
Connection refused
```

when attempting to connect to:

```text
127.0.0.1:25565
```

**Root cause**

The Java Agent attempted to connect before the Rust DataBus had successfully bound its TCP listener.

The original asynchronous startup arrangement made the listener startup race harder to detect.

In Fusion mode, multiple child processes also needed to share a single DataBus rather than independently attempting to bind the same address.

**Solution**

Changed the Rust DataBus startup function:

```rust
fn start_data_bus() -> std::io::Result<()>
```

The listener is now bound synchronously before the accept thread is spawned.

The startup error is propagated to the caller.

Fusion mode starts one shared DataBus in the parent process and sets:

```text
JVM_COMBINER_BUS_EXTERNAL=1
```

in both child environments.

Standalone Fabric and NeoForge modes start their own DataBus unless this environment variable is present.

**Verification**

Standalone NeoForge successfully produced logs resembling:

```text
[DataBus] 路由总线已启动，监听 127.0.0.1:25565
[DataBus] 127.0.0.1:59996 注册为 'neoforge'
[BusAgent:neoforge] Connected to DataBus
```

Both Fabric and NeoForge have also successfully registered with the same Fusion DataBus in a concurrent launch.

---

## 6.2 Client Registration and Message Routing

<badge color="success">Verified prototype</badge>

**Symptoms**

Both clients could connect to TCP, but messages needed a reliable destination and source identity.

**Solution**

Implemented named client registration and JSON message routing.

The clients register using messages such as:

```json
{"register":"fabric"}
```

and:

```json
{"register":"neoforge"}
```

Messages use a destination field:

```json
{
  "to": "neoforge",
  "type": "player_move",
  "x": 3.0,
  "y": 64.0,
  "z": 8.5
}
```

The Rust DataBus forwards messages to the registered destination and attaches the sender identity as `from`.

**Verification**

The following communication pattern has been verified:

```text
Fabric -> DataBus -> NeoForge
NeoForge -> DataBus -> Fabric
```

The `hello` / `ack` routing test succeeded.

**Important distinction**

The earlier prototype and recorded `hello` / `ack` run used TCP. The current
uncommitted Fusion worktree instead uses a private macOS Unix-domain socket;
do not treat the historical TCP endpoint as the active transport.

It is not a shared-memory bus and does not provide true zero-copy transfer semantics.

---

## 6.3 DataBus Disconnection and Reconnection

<badge color="warning">Requires additional stress testing</badge>

**Symptoms**

A sandbox may lose its TCP connection while the other sandbox continues running.

Potential consequences include:

- Lost movement messages.
- Stale player state.
- Delayed synchronization after reconnection.
- A sender believing that an old state has already been transmitted.

**Existing implementation**

The Java Agent attempts to reconnect when its socket connection fails.

The Rust DataBus maintains separate client connections and writer channels.

**Remaining work**

- Explicit connection-state tracking.
- Reconnection backoff.
- State resynchronization after reconnect.
- Heartbeat monitoring.
- Handling duplicate or stale messages.
- Detecting disconnected destination clients.

A successful TCP write should not be treated as proof that the remote game has applied the state.

---

## 6.4 Concurrent TCP Writes

<badge color="success">Improved</badge>

**Symptoms**

Multiple threads may attempt to write messages to the same client connection.

Without synchronization, JSON messages could become interleaved or corrupted.

**Solution**

The Rust DataBus uses a separate writer thread and an `mpsc` channel for each connection.

Conceptually:

```text
Client Handler
      |
      v
  mpsc Sender
      |
      v
  Writer Thread
      |
      v
  TCP Stream
```

This keeps actual socket writes serialized for each connection.

The Java Agent also synchronizes its writes around the shared `PrintWriter`.

**Remaining concern**

Connection replacement and shutdown behavior should continue to be tested under concurrent reconnect conditions.

## 6.5 One-Way State Authorization and Process Identity

<badge color="warning">UDS authorization and source tests present; live Fusion validation pending</badge>

**Requirement**

Fabric is the sole publisher of authoritative player/entity state. A NeoForge
peer must not publish protected state, and a rejected message must not be
forwarded or disconnect the sender.

**Current worktree implementation**

The current Fusion DataBus is a Unix-domain socket with owner-only permissions,
not the earlier TCP listener. Fusion authorizes a child role/PID before it
connects. The server obtains the peer identity from macOS kernel credentials,
checks the process start time against the parent authorization, binds one
connection to that role, and revalidates the authorization before routing.
Client-supplied `register` and `from` identity fields are rejected. Revoking an
authorization removes its registration and closes its stream after queued
messages are drained.

Protected state types from non-Fabric peers return
`state_authority_violation` without being routed. The source also bounds peer
count, message size, and output queues. Targeted tests cover authorized
routing, forged identity fields, unauthorized peers, sender continuity,
revocation, and writer barriers. These tests do not replace a live Fusion
session test.

**Agent and mod-generation identity**

Agent HELLO v2 reports loader, PID, session, authority epoch, Agent version,
build ID, protocol version, and Agent JAR SHA-256. NeoForge additionally reports
its generation ID and manifest hash. Rust compares the reported identity with
the authorized process, selected Agent JAR, and expected NeoForge generation.
Tests cover HELLO parsing, loader mismatch rejection, dual-Agent consistency,
and generation mismatch behavior. The current source was compiled, and an
existing packaged Agent passed the HELLO integration test; that JAR was not
rebuilt from the current source during this check.

**Remaining work**

- Rebuild `target/combiner-agent.jar` from `java_agent/` and verify the JAR contents.
- Run Fusion with real Fabric/NeoForge children; test authorization, revocation,
  reconnect, rejection/no-forwarding, and normal player-state delivery.
- Validate the current UDS DataBus on supported macOS configurations; other
  operating systems are not supported by this implementation yet.
- Preserve only explicitly defined reverse-direction requests, diagnostics,
  and acknowledgements; do not make NeoForge an authoritative state publisher.

# 7. Java Agent and Runtime Instrumentation Problems

The current Fusion Agent source is in `java_agent/`; the packaging script
builds `target/combiner-agent.jar`. `bus_test/` contains earlier harnesses and
prototype code.

## 7.1 Java Agent Injection and Class Transformation

<badge color="success">Verified</badge>

**Objective**

Inject runtime instrumentation without requiring direct Mixin integration for every diagnostic or synchronization task.

**Implementation**

The Rust launcher supplies a Java Agent through JVM startup arguments:

```text
-javaagent:/path/to/bus-agent.jar
```

The Agent uses:

```java
public static void premain(
    String agentArgs,
    Instrumentation instrumentation
)
```

A `ClassFileTransformer` observes classes loaded by the Fabric runtime.

**Verification**

Example output:

```text
[BusAgent:fabric] premain
[BusAgent:fabric] MC-CLIENT: net/minecraft/client/main/Main loader=KnotClassLoader
[BusAgent:fabric] MC-CLIENT: net/minecraft/client/ClientBrandRetriever loader=KnotClassLoader
```

This establishes that the Agent can be initialized and can observe classes loaded by Fabric's KnotClassLoader.

It does not mean that arbitrary runtime class modification or Mixin conflict resolution has already been implemented.

---

## 7.2 Fabric Player Monitor NullPointerException

<badge color="success">Resolved</badge>

**Symptoms**

The Fabric monitoring thread repeatedly produced `NullPointerException` errors.

The failure originated around:

```text
BusAgent.monitorFabricPlayer
```

**Root cause**

The monitor attempted to inspect the Minecraft instance before Fabric had fully initialized its game instance.

The relevant reference was still:

```java
fabricMcInstance == null
```

**Solution**

Added null protection and a wait/retry path.

The monitor now waits for the Minecraft instance before attempting player discovery.

**Verification**

The monitor produced clean initialization output:

```text
[BusAgent:fabric][INIT] SUCCESS: flk
```

The earlier repeated NPE spam was eliminated.

---

## 7.3 NeoForge Player Discovery Initialization Race

<badge color="success">Resolved for player discovery</badge>

**Symptoms**

The DataBus could receive Fabric `player_move` messages while NeoForge still had:

```java
nfMcInstance == null
```

or:

```java
nfMcClass == null
```

The original receive-side initialization path depended on incoming synchronization messages.

If a message arrived before the Minecraft client was ready, the synchronization handler could not safely access the game state.

**Root cause**

NeoForge's Minecraft lifecycle and the DataBus connection lifecycle were independent.

The original implementation initialized the NeoForge Minecraft reference only when the receive handler needed it.

This created a timing dependency between remote messages and local client initialization.

**Solution**

Added an independent NeoForge monitoring thread.

The monitor repeatedly:

1. Searches for the loaded `net.minecraft.client.Minecraft` class.
2. Calls the static `getInstance()` method.
3. Waits for a non-null Minecraft instance.
4. Schedules readiness checks through `Minecraft.execute()`.
5. Checks `ClientLevel`.
6. Checks `LocalPlayer`.
7. Logs readiness transitions.

The monitor also uses an atomic flag to avoid scheduling duplicate probes.

**Verification**

The following messages were observed:

```text
[BusAgent:neoforge][MONITOR] thread started
[BusAgent:neoforge][INIT] Minecraft instance found
[BusAgent:neoforge][INIT] ClientLevel ready
[BusAgent:neoforge][LIVE] LocalPlayer ready
```

This verifies that NeoForge player discovery works in the tested client session.

It does not yet verify bidirectional state synchronization.

---

## 7.4 Runtime Reflection and Minecraft Mapping Differences

<badge color="warning">Version-specific implementation</badge>

**Symptoms**

Minecraft methods are not always accessible through the same method names across different runtime environments.

Directly using development names can fail when the runtime uses obfuscated names.

**Fabric implementation**

The tested Fabric 1.21.4 environment required reflective access to methods identified through local mappings and runtime inspection.

The current implementation uses method names including:

```text
dA
dC
dG
dL
dN
cj
```

These correspond to the player position, rotation, and sprint-state accessors in the tested runtime.

**NeoForge implementation**

NeoForge uses a different runtime setup.

The NeoForge sender is designed to resolve methods independently rather than reusing Fabric's method cache.

The expected Mojang-style method names include:

```java
getX()
getY()
getZ()
getYRot()
getXRot()
isSprinting()
```

**Remaining work**

- Resolve method mappings dynamically.
- Verify mappings against each exact Minecraft version.
- Avoid hardcoded names where practical.
- Detect missing or incompatible methods without repeatedly flooding the logs.
- Support future Minecraft versions.

---

# 8. Cross-Version Player Mirroring and State Synchronization

Tested version combination:

```text
Fabric     Minecraft 1.21.4
NeoForge   Minecraft 1.21.1
```

## 8.1 NeoForge Remote Player Initialization

<badge color="success">Prototype implemented</badge>

**Objective**

Create a remote player entity in the NeoForge sandbox to represent the Fabric local player.

**Implementation**

The NeoForge Agent uses reflection to access Minecraft runtime classes and construct a `RemotePlayer`.

The mirror is given a recognizable name:

```text
FabricMirror
```

Its UUID is derived from a stable identifier associated with the Fabric mirror.

A high candidate entity ID is used to reduce the risk of colliding with ordinary game entities.

**Verification**

The NeoForge client successfully displayed the injected mirror player in the tested environment.

This proves that the NeoForge runtime can accept a remotely controlled player entity through the current reflection-based prototype.

**Remaining work**

- Stable UUID management.
- Entity ID collision handling.
- Duplicate entity prevention.
- Respawn and disconnect handling.
- Dimension transitions.
- Player removal when the source disconnects.
- Compatibility with different Minecraft versions.

---

## 8.2 Fabric and NeoForge Mirror Appearing in Different Environments

<badge color="warning">Under investigation</badge>

**Symptoms**

Fabric displayed the local player in a forest environment.

NeoForge also displayed the `FabricMirror` entity, but the mirror appeared in an underground enclosed area.

The two clients did not appear to show the same surrounding environment.

**Possible causes**

The clients were running different Minecraft versions:

```text
Fabric:   1.21.4
NeoForge: 1.21.1
```

Potential explanations include:

- Different terrain-generation behavior.
- Different world seeds.
- Different dimension state.
- Different chunk availability.
- Different client world initialization timing.
- Different coordinates or coordinate interpretation.
- Differences in the mirror entity's initialization and positioning.

The exact cause has not been confirmed.

**Current investigation**

The DataBus successfully forwarded Fabric's player coordinates, and NeoForge successfully displayed the mirror entity.

The next step is to compare both clients':

- X, Y, and Z coordinates.
- Dimension identifiers.
- World seeds.
- Loaded chunk positions.
- Local-player position.
- Mirror-player position.

**Remaining work**

Establish whether the discrepancy originates from world generation, world state, chunk loading, or entity synchronization.

A matching coordinate alone does not guarantee identical terrain or world state across different Minecraft versions.

---

## 8.3 Minecraft Automatically Pauses When the Window Loses Focus

<badge color="warning">Requires final dual-client verification</badge>

**Symptoms**

When switching to a browser or another application, one or both Minecraft clients automatically entered the ESC pause menu.

This interfered with testing two clients simultaneously.

**Investigation**

Checked Minecraft's automatic pause behavior when the game window loses focus.

Tested the relevant keyboard setting:

```text
F3 + P
```

Also inspected the individual client configurations:

```text
options.txt
```

**Remaining work**

Verify that both clients continue running after focus changes.

In particular, confirm that:

- The world simulation continues.
- The game thread continues processing scheduled tasks.
- Player-state sampling continues.
- DataBus messages continue to be transmitted.
- Mirror entities continue to update.

Disabling automatic pause is not by itself proof that every synchronization task remains active.

---

## 8.4 Fabric-to-NeoForge State Synchronization

<badge color="success">Proof of concept verified</badge>

**Implementation**

The Fabric Agent:

1. Locates the Fabric Minecraft instance.
2. Discovers the local player.
3. Extracts coordinates, rotation, and sprint state.
4. Constructs a JSON `player_move` message.
5. Sends it to the Rust DataBus.

The DataBus routes the message to NeoForge.

The NeoForge Agent receives and parses the message and updates the mirror entity through the Minecraft game thread.

**Message example**

```json
{
  "to": "neoforge",
  "type": "player_move",
  "x": 3.0,
  "y": 64.0,
  "z": 8.5,
  "yaw": 90.0,
  "pitch": 0.0,
  "sprint": false
}
```

**Verified capabilities**

- Fabric player-state extraction.
- TCP message transmission.
- Rust DataBus routing.
- NeoForge message reception.
- NeoForge JSON parsing.
- NeoForge mirror entity update.

**Remaining work**

The current implementation is a proof of concept. It requires more testing for movement smoothness, network latency, entity lifecycle, and version compatibility.

---
## 8.5 NeoForge-to-Fabric Synchronization - Historical Design

<badge color="warning">Superseded by the one-way authority architecture</badge>

**Historical objective**

The original prototype considered a reverse player-state synchronization path:

```text
NeoForge LocalPlayer
       |
       v
NeoForge Java Agent
       |
       v
Rust DataBus
       |
       v
Fabric Java Agent
```
The original design attempted to make both sandboxes publish their local-player movement state and mirror the remote player.

### Why this design was retired

Bidirectional authoritative player-state synchronization creates two competing sources of truth.

Different Minecraft versions, independent game loops, and different world states introduce conflicts that require additional ownership, conflict-resolution, and feedback-loop prevention mechanisms.

The current prototype does not need two authoritative player-state publishers.

### Current implementation status
- The NeoForge Agent monitor currently consumes `player_move` and does not sample/publish its local player state.
- NeoForge is intended to operate as a receiver-only client.
- Current Fusion source uses a private macOS UDS and parent-authorized process roles, checked against kernel peer credentials and process-instance identity.
- The Rust source rejects protected state from unauthorized peers before routing and returns `state_authority_violation`; targeted tests pass, but live Fusion delivery, revocation, and connection continuity remain unverified.
- Earlier TCP registration names were client-supplied and unauthenticated; do not describe that historical mechanism as current Fusion identity.

### Current architecture policy

Fabric is the sole authoritative publisher of player movement state.

NeoForge receives Fabric player_move messages and updates its remote-player mirror. NeoForge must not publish authoritative player_move messages back to Fabric.

Future reverse-direction messages may include explicitly defined interaction requests, acknowledgements, diagnostics, or capability reports. Each requires its own protocol definition and authorization rules.

**Remaining work**

- Rebuild and package the current Java Agent source from `java_agent/`.
- Verify that NeoForge no longer publishes local-player movement state.
- Runtime-test UDS role authorization/revocation, rejection without forwarding, and normal delivery.
- Verify that permitted reverse-direction message types remain supported.

The historical bidirectional design is retained for architectural context.

## 8.6 Entity Synchronization Draft; Removal Semantics Unverified

<badge color="warning">Current Java source compiles; packaged/live behavior remains unverified</badge>

The current `java_agent/CombinerBusAgent.java` source samples living Fabric
entities on the client thread, bounded to 64 entities within 64 blocks. It
emits UUID-keyed spawn/update messages when a sampled entity is new or its
tracked state changes. The NeoForge branch parses those messages, creates or
updates mirrors, and sends sequence-based acknowledgements; Fabric retains
pending sequence state for retry. The source also emits `monster_remove` when
a previously tracked entity is absent from the current sample.

That removal trigger is not yet a trustworthy despawn signal: an entity can
leave the 64-block sample radius or fall outside the sample cap while still
existing in the source world. The current source therefore demonstrates a
message path, not reliable hostile-mob removal. Sampling filters for living
entities and should not be described as hostile-only without a narrower type
check.

**Remaining work**

- Rebuild/package `target/combiner-agent.jar` from `java_agent/` and verify its
  classes match the source.
- Define authoritative despawn/world-change semantics before relying on
  `monster_remove`.
- Runtime-test entity creation/update, removal, ACK/retry ordering, world
  transitions, disconnects, and reconnect recovery with both loaders.

## 8.7 Window Registration and Read-Only macOS Discovery

<badge color="warning">Prototype implemented; live Minecraft validation pending</badge>

The Rust Window Manager accepts loader-process registrations from the Java
bridge, tracks process ID, loader, role, and protocol version, and exposes the
registrations to the owning Rust process. The Java bridge has retry and explicit
rejection behavior. Rust tests cover registration lifecycle and PID association;
the Java harness verifies registration, reconnect, and rejection for Fabric,
Forge, and NeoForge labels.

The Window Manager also checks the local peer's kernel-provided PID and audit
token and validates the declared loader, role, protocol, and registered PID.
Fusion associates a registration only with a child PID confirmed live in the
current supervision pass. The Window Manager and DataBus have separate identity paths. The current
Fusion DataBus uses parent-authorized UDS roles and kernel peer credentials;
the historical TCP client names remain self-asserted and unauthenticated.

On macOS, the project can enumerate on-screen windows and associate them with
registered JVMs by PID. An optional Accessibility API probe reads window titles
and bounds when the user has granted Accessibility permission. Position/size
transaction and rollback code is retained as staged Rust infrastructure, but
the public mutation gate rejects writes with `WindowMutationDisabled`. Fusion
directly owns the NeoForge Java child; registration association requires the
matching child PID to be confirmed live in the current supervision pass.
Embedding and composition are not implemented, and the test suite does not
establish portability beyond macOS.

**Remaining work**

- Verify process registration and window association with live Minecraft
  clients, including macOS permission handling.
- Validate the read-only Control UDS and macOS Accessibility behavior with live
  clients; keep writes disabled until process-instance identity, authorization,
  and recovery are reviewed.
- Resolve and validate the previous partial-mutation/failed-rollback incident
  before relying on any mutation path; decide the intended UX before pursuing
  embedding or composition.
- Investigate Windows and Linux separately; their window APIs are not
  implemented by this macOS probe.

## 8.8 Partial macOS Window Mutation and Failed Rollback

<badge color="danger">Unresolved; do not treat window recovery as verified</badge>

A real macOS window operation changed some geometry, then failed its read-back
verification. The transaction attempted to restore the original bounds, but
could not safely reacquire a matching Accessibility (AX) window. The requested
change therefore did not complete, and successful recovery was not confirmed.

This is harder than a normal setter error: CoreGraphics window discovery and
the Accessibility API are separate observations and may briefly disagree
during a layout change. A title alone is also insufficient to identify a
window. Treating every failed AX read as a missing value can obscure whether
the cause was an API error, invalid returned data, or an absent/ambiguous
candidate.

Transaction and rollback helpers remain in source as staged infrastructure;
the public setter is blocked by a fail-closed gate and returns
`WindowMutationDisabled`. The previous incident is not resolved, and the
retained implementation is not proof that a live window can be restored.
The read-only inspection path now applies AX messaging timeouts and
deadline-aware checks, but individual candidate attribute read failures can
still be omitted from the inspection result.

**Resolution direction**

- Preserve and revalidate window identity independently from geometry before
  any write or rollback; refuse mutation when identity is ambiguous.
- Report the specific failing stage and AX read/decode result instead of
  collapsing failures into “window not found.”
- Keep the mutation gate closed until trusted process-instance identity,
  transaction authorization, and recovery validation are reviewed.
- Add non-destructive tests for partial writes, mismatches, and rollback
  failures; validate live-window behavior separately before relying on it.

Until that work and live verification are complete, do not consider rollback
reliable or retry window mutations blindly.

## 8.9 Control UDS Deadlines and Bounded AX Inspection

<badge color="warning">Read-only path implemented; live macOS behavior unverified</badge>

The Control UDS currently exposes a read-only dry-run path. The server applies
a 500 ms request-read budget and starts a separate 5-second execution deadline
after a request has been parsed and before its handler runs. The deadline is
passed through window discovery, dry-run matching, and AX inspection. Expiry
returns a rejected response with `accepted: false` and
`transaction_ready: false`.

The client uses a 2-second absolute deadline for post-connect request I/O and
updates read/write timeouts from the remaining budget. Rust's standard Unix
socket `connect()` has no corresponding timeout API, so this does not guarantee
that connection establishment itself completes within two seconds. AX calls
use a 500 ms messaging timeout and check the execution deadline before and
after system calls. A deadline can stop subsequent stages but cannot cancel an
AX call already in progress.

AX enumeration rejects more than 32 windows instead of truncating the list.
The dry-run gathers all requested titles per PID and reads geometry only for
matching titles; the full inspection path remains available to staged
rollback code. Focused tests cover deadline propagation and stopping later
stages without sleeping or claiming that AX calls can be interrupted.

These safeguards do not resolve the partial-mutation incident and do not
authorize writes. The mutation gate remains closed, and no live Minecraft
window, apply, or restore validation is claimed.

## 8.10 Read-Only Diagnostics and Bounded Logs

<badge color="warning">Source implemented; live operator workflow pending</badge>

Troubleshooting a multi-process launcher requires distinguishing launcher
state, child-process state, window registrations, and output from separate
JVMs. A single failure message or an unbounded combined console does not
provide enough context to tell which process or stage failed.

Fusion now exposes read-only process/window diagnostic snapshots and a
bounded child-output log stream over local Unix sockets. The log interface
includes source, stream, severity, cursors, and gap/eviction information so a
consumer can detect when old records have rolled out of the ring buffer. The
Ink terminal UI presents dashboard, process, window, diagnostics, and log
views. Rust tests pass, the UI type-checks, and the local Swift scaffold
type-checks; these checks do not prove the complete TUI-to-live-Fusion IPC
workflow.

The performance view deliberately reports metrics as unavailable: no verified
CPU, memory, or queue-depth telemetry is currently published. The separate
Swift overlay code is only a local model/IPC scaffold; its entry point creates
and displays no native `NSWindow`, is not integrated with Fusion, and does
not implement window manipulation.

**Remaining work**

- Exercise the local diagnostics and log sockets with a running Fusion session
  and verify reconnect, cursor-gap, and shutdown behavior.
- Add real performance telemetry before presenting performance values.
- Decide whether to retain and package the Swift scaffold; do not describe it
  as a functioning native overlay.

# 9. ClassLoader Isolation and Mixin Compatibility

<badge color="warning">Major unresolved research area</badge>

## 9.1 `parent = null` Is Not a Complete Isolation Strategy

**Problem**

The original architecture considered using:

```java
new URLClassLoader(urls, null)
```

to isolate different loader environments.

However, a completely isolated parentless ClassLoader cannot automatically access the Java platform classes and other shared runtime dependencies required by real loaders.

**Challenges**

Real Minecraft loaders depend on:

- `java.lang.*`
- `java.util.*`
- Reflection APIs.
- Java networking.
- Native library interfaces.
- Runtime services.
- Shared platform interfaces.

**Research direction**

Investigate a controlled parent ClassLoader or hybrid delegation model.

The objective is to isolate loader-specific classes without breaking access to required Java platform classes.

---

## 9.2 Mixin Conflicts Across Independent Loader Environments

<badge color="warning">Not solved</badge>

**Problem**

Fabric and Forge/NeoForge use different Mixin integration and transformation pipelines.

Running both environments in a shared JVM introduces questions about:

- Transformation ordering.
- Duplicate target transformations.
- Class definition ownership.
- Injection conflicts.
- Static state shared across class loaders.
- Transformation visibility between isolated environments.

**Potential approaches**

- Independent transformation environments.
- Explicit transformation ownership.
- Bytecode inspection and conflict detection.
- Priority-based transformation rules.
- Controlled compatibility interfaces.

No general-purpose Mixin conflict solution has been implemented yet.

---

## 9.3 Shared Minecraft Classes and Native Runtime State

<badge color="warning">Not solved</badge>

**Problem**

ClassLoader isolation is difficult when two environments depend on classes representing similar or identical Minecraft runtime concepts.

Even if two ClassLoaders can load the same class name independently, the resulting Java types are not interchangeable.

This creates problems for:

- Entity references.
- Minecraft client instances.
- Static singleton fields.
- Event objects.
- Rendering state.
- Native resources.
- Shared game data.

**Research direction**

Keep loader-specific objects inside their own runtime boundaries and exchange serialized data through explicit interfaces.

Avoid passing arbitrary Java objects directly between isolated environments.

---

# 10. Performance and Synchronization Challenges

## 10.1 Different Minecraft Tick Rates

<badge color="warning">Not fully investigated</badge>

**Problem**

Different Minecraft clients may not process game ticks at identical rates.

Possible causes include:

- Different frame rates.
- Different CPU scheduling.
- Different JVM garbage collection behavior.
- Different world loading times.
- Different client pause states.

A simple position update is therefore not guaranteed to arrive at the same logical tick on both clients.

**Future work**

Investigate:

- Timestamped messages.
- Sequence numbers.
- Interpolation.
- Extrapolation.
- Stale-state detection.
- Bounded update queues.

---

## 10.2 Lockstep Synchronization and Double Stuttering

<badge color="warning">Design concern</badge>

**Problem**

A strict lockstep architecture could make both clients wait for each other's game-state progress.

This risks producing a double-stuttering problem:

1. One client waits for a synchronization message.
2. The other client is delayed by its own frame or tick processing.
3. Both clients experience additional latency.
4. The synchronization delay propagates between the two environments.

**Design direction**

The initial implementation should avoid making the Rust kernel a global game-tick authority.

Instead, investigate asynchronous state replication with:

- Local simulation.
- Timestamped updates.
- Bounded buffering.
- Interpolation.
- Explicit consistency rules.

The DataBus should transport state rather than control every game tick.

---

## 10.3 No-Cheat and Server-Authoritative Interaction

<badge color="warning">Future research</badge>

**Problem**

Some players and server environments impose strict no-cheat requirements.

Directly injecting remote entities or modifying client-side state may not be acceptable in such environments.

Player movement synchronization alone does not solve:

- Server-side authority.
- Collision validation.
- Inventory consistency.
- Attack registration.
- Interaction ordering.
- Anti-cheat compatibility.

**Design direction**

Prioritize version compatibility and entity-state replication before implementing left-click and right-click synchronization.

Future interaction synchronization should distinguish between:

- Client-side visual state.
- Server-authoritative game actions.
- Validated interaction events.
- Replicated results.

The project should not assume that client-side entity injection is equivalent to a legitimate server-side player.

---

# 11. Dependency Resolution and Cross-Platform Support

## 11.1 Static Dependency Paths

<badge color="warning">Partially implemented</badge>

**Problem**

Some experimental launch configurations still rely on manually inspected dependency paths or copied JAR files.

This makes the launcher sensitive to:

- Minecraft version changes.
- Loader version changes.
- Library updates.
- Different installation layouts.

**Current implementation**

The Fabric dependency resolver reads Minecraft version metadata and applies platform rules.

Some Forge and NeoForge configurations still require more specialized module-path handling.

**Remaining work**

Implement a unified dependency-resolution layer that understands:

- Minecraft version manifests.
- Fabric loader dependencies.
- Forge and NeoForge installer metadata.
- JPMS module dependencies.
- Platform-specific native libraries.
- Dependency checksums.

---

## 11.2 macOS-Specific Launch Behavior

<badge color="warning">Partially handled</badge>

**Problem**

Some launch requirements are specific to macOS.

Examples include:

```text
-XstartOnFirstThread
```

and the selection of ARM64 native libraries.

**Current implementation**

The launcher includes platform-specific dependency filtering and native library paths for the tested macOS environment.

**Remaining work**

Validate the same launch pipeline on:

- macOS Intel.
- macOS Apple Silicon.
- Windows x86-64.
- Linux x86-64.
- Linux ARM64, if supported by the selected Minecraft and loader versions.

---

# 12. Summary of Current Problem Status

| Area | Current status |
|---|---|
| Rust JNI integration | <badge color="success">Verified</badge> |
| Basic URLClassLoader isolation | <badge color="success">Verified</badge> |
| Fabric 1.21.4 startup | <badge color="success">Verified</badge> |
| NeoForge 1.21.1 startup | <badge color="success">Verified</badge> |
| Forge 1.21.4 startup | <badge color="success">Experimental success</badge> |
| Forge 1.16.5 startup | <badge color="danger">Unresolved</badge> |
| Historical Rust TCP DataBus prototype | <badge color="success">Routing verified; not the current Fusion transport</badge> |
| Current macOS UDS DataBus | <badge color="warning">Source implemented; targeted tests pass; live Fusion validation pending</badge> |
| DataBus connection startup race | <badge color="success">Resolved</badge> |
| Parent-authorized process identity and UDS routing | <badge color="warning">Implemented in source; subprocess tests pass; live Fusion validation pending</badge> |
| Source-level one-way state message rejection | <badge color="warning">Implemented; targeted tests pass; live runtime test pending</badge> |
| Authenticated Window Manager bridge peer | <badge color="success">Kernel PID/audit-token checks implemented; live validation pending</badge> |
| Agent HELLO v2 and JAR/generation identity | <badge color="warning">Source and consistency tests pass; fresh package/live validation pending</badge> |
| NeoForge mod-generation manifest verification | <badge color="warning">Source and targeted tests pass; live refresh/restart validation pending</badge> |
| Java Agent injection | <badge color="success">Verified</badge> |
| Fabric player discovery | <badge color="success">Verified</badge> |
| NeoForge player discovery | <badge color="success">Verified</badge> |
| Fabric-to-NeoForge state transfer | <badge color="success">PoC verified</badge> |
| NeoForge RemotePlayer injection | <badge color="success">PoC verified</badge> |
| Fabric entity sampling and spawn/update | <badge color="warning">Current source compiles; package/runtime verification pending</badge> |
| `monster_remove` semantics | <badge color="danger">Draft path present; sample-set absence can misreport despawn</badge> |
| NeoForge entity receive/mirroring and ACK/retry | <badge color="warning">Current source compiles; package/runtime verification pending</badge> |
| Rust Window Manager and Java bridge lifecycle | <badge color="success">Unit and bridge-harness tests pass</badge> |
| NeoForge Java child ownership and live-child registration association | <badge color="success">Implemented with fail-closed supervision</badge> |
| macOS window discovery and PID association | <badge color="warning">Implemented; live Minecraft validation pending</badge> |
| Read-only Control UDS dry-run and deadline propagation | <badge color="warning">Implemented and unit-tested; live macOS behavior pending</badge> |
| AX message timeout, 32-window cap, and target-title filtering | <badge color="warning">Implemented and unit-tested; AX system calls remain non-cancellable</badge> |
| Window mutation gate | <badge color="success">Closed; setters reject with `WindowMutationDisabled`</badge> |
| macOS window position/size transaction and rollback | <badge color="danger">Staged behind gate; live recovery unresolved</badge> |
| Read-only diagnostics and bounded log API | <badge color="success">Implemented; live UI/IPC workflow pending</badge> |
| Terminal UI performance telemetry | <badge color="warning">Unavailable; no verified metrics source</badge> |
| Window embedding or composition | <badge color="warning">Not implemented</badge> |
| Bidirectional player mirroring | <badge color="warning">Not a current goal</badge> |
| Cross-version world consistency | <badge color="warning">Under investigation</badge> |
| Same-JVM real-loader isolation | <badge color="warning">Not solved</badge> |
| General Mixin conflict resolution | <badge color="warning">Not solved</badge> |
| True zero-copy DataBus | <badge color="warning">Not implemented</badge> |
| General mod interoperability | <badge color="warning">Not implemented</badge> |
| Cross-platform verification | <badge color="warning">Incomplete</badge> |
| P2 & Plan B Soak (30m / 2h) | <badge color="success">Verified (8h Soak SKIPPED_BY_POLICY)</badge> |
| Post-P2 Phases 1–3 (50 workflows A–F) | <badge color="success">PASS (`reports/fusion_50_product_completion_acceptance.json`)</badge> |
| Stages 10–14 (Ops, Observability, Compat, RC, Security) | <badge color="success">Verified (`reports/stage10`–`stage14`)</badge> |
| S6 Security Audit & Release Gate | <badge color="success">Verified (`real_execution_authorization_pending: true`)</badge> |
| Stage 15 Java Agent bridges (blocks, beds/doors, container, combat/drop) | <badge color="warning">MOCK_VERIFIED (`docs/stage15_status.md`); live MC 1.21.4 E2E pending</badge> |
| Real Create JAR calibration (API / bytecode / runtime) | <badge color="warning">PENDING</badge> |
| Phase 4 security hardening & capability enablement | <badge color="warning">Not started; all high-risk mutation gates disabled</badge> |

---

# 13. Recommended Development Priorities

The following order minimizes the risk of expanding the architecture before the current prototype is stable.

### Priority 1 — Enforce and Stabilize One-Way Player-State Authority

**Goal:** Enforce Fabric as the sole authoritative player-state publisher and keep NeoForge receiver-only.

- [x] Establish Fabric as the sole authoritative player-state source.
- [x] Remove the active NeoForge player-state sampling call from the edited monitor source.
- [x] Implement source-level rejection of protected player/monster state message types from non-Fabric registrations.
- [x] Add parent-authorized process identity, kernel peer checks, and protocol-v2 Agent HELLO in the current UDS source.
- [ ] Rebuild and package the current Java Agent source from `java_agent/`.
- [ ] Runtime-test live role authorization, revocation, rejection/no-forwarding, and sender continuity.
- [ ] Verify Fabric-to-NeoForge player-state delivery with the packaged Agent.
- [ ] Test reconnect behavior and fresh state transmission.
- [x] Add protocol version, sequence numbers, timestamps, and session/authority fields in Java source.
- [ ] Validate schemas and reject stale/out-of-session updates end-to-end.
- [ ] Reject stale or out-of-session player-state updates.

### Priority 2 — Complete the Hostile-Mob Synchronization Prototype

- [x] Sample Fabric living entities and emit spawn/update messages from Java source.
- [x] Commit NeoForge spawn/update receive, entity-mirror, world-change cleanup, and ACK/retry source.
- [x] Add a preliminary `monster_remove` message path.
- [ ] Replace sample-set absence with reliable despawn detection and test removal semantics.
- [ ] Rebuild/package the Java Agent and runtime-test the end-to-end path before describing mob synchronization as a feature.

### Priority 3 — Improve Entity Lifecycle Management

- [ ] Stable remote-player UUID.
- [ ] Entity ID collision prevention.
- [ ] Spawn and despawn handling.
- [ ] Dimension-change handling.
- [ ] Disconnect cleanup.

### Priority 4 — Improve Synchronization Quality

- [ ] Timestamped messages.
- [ ] Sequence numbers.
- [ ] Stale-state detection.
- [ ] Interpolation.
- [ ] Network latency measurement.
- [ ] Tick-rate independence.

### Priority 5 — Expand Cross-Version Compatibility

- [ ] Verify method mappings dynamically.
- [ ] Test identical Minecraft versions on both sides.
- [ ] Test different world seeds.
- [ ] Compare dimension and chunk state.
- [ ] Test multiple loader versions.

### Priority 6 — Return to the Original Microkernel Architecture

- [ ] Develop a controlled ClassLoader delegation model.
- [ ] Investigate real-loader isolation inside one JVM.
- [ ] Define Mixin transformation boundaries.
- [ ] Develop a stable shared data interface.
- [ ] Investigate shared-memory transport.

## Development Order

The intended implementation order is:

1. Rebuild and verify `target/combiner-agent.jar` from `java_agent/`.
2. Runtime-test parent-authorized UDS identity, role revocation, protected-message rejection, no forwarding, and sender continuity.
3. Verify Fabric-to-NeoForge player-state delivery with the rebuilt Agent.
5. Test heartbeat timeout, mirror removal, reconnect, and fresh-state recovery.
6. Rebuild/runtime-test the NeoForge entity receiver and ACK/retry path; replace draft removal detection with reliable despawn semantics.
7. Improve entity lifecycle handling and failure recovery.
8. Add protocol versioning, timestamps, sequence numbers, and session generations.
9. Expand entity and gameplay synchronization features.
10. Continue launcher refactoring and cross-version compatibility testing.

## Current Development Focus

As of 2026-12-15, the uncommitted Fusion worktree has a private macOS UDS DataBus, parent-authorized process identity, Agent HELLO v2, and SHA-256-verified NeoForge mod generations. Ten DataBus tests, five generation/Agent consistency tests, one packaged-Agent HELLO integration test, and Java source compilation passed. The existing packaged JAR was not rebuilt from current source, and no live Fusion/Minecraft session was tested. Window-control source still includes direct NeoForge Java-child ownership, fail-closed live-child association, and bounded read-only Control/AX stages. The earlier macOS partial mutation still has no confirmed recovery; the mutation gate remains closed.

**Next milestone:**

Rebuild/package the current Java Agent, run live Fusion authorization and player-state tests, verify entity ACK/retry and reconnect behavior, and replace the sample-set-based `monster_remove` draft with reliable despawn semantics.
---

## Final Note

JVM Mod Combiner is an experimental systems project.

A successful Minecraft launch, a successful TCP message transfer, and a successful remote-player injection are separate engineering milestones. None of them alone establishes complete cross-loader compatibility.

The project deliberately records unsuccessful experiments and incomplete solutions because understanding the failure modes is essential to designing a stable runtime architecture.

The immediate objective is to make the existing two-process prototype reliable before attempting more ambitious same-JVM isolation and general mod interoperability.
