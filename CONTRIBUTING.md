# Contributing to JVM Mod Combiner

Thank you for your interest in contributing. This project is an experimental
cross-loader interoperability prototype; contributions should improve it
without overstating verified Minecraft or mod compatibility.

## Ways to contribute

- Fix bugs or add focused Rust and Java tests.
- Improve JVM orchestration, DataBus protocol handling, or window management.
- Harden manifests, process supervision, IPC authentication, and rollback behavior.
- Document verified behavior and clearly separate it from prototype limitations.
- Report reproducible bugs with the loader, Minecraft version, JDK, OS, and logs.

## Development requirements

- Rust and Cargo
- JDK 21 for Java Agent and Java test builds
- macOS is required for some window-management features
- Minecraft and loader runtimes as needed for integration testing

Set `JAVA_HOME` when building the Java Agent:

```bash
export JAVA_HOME="/path/to/jdk-21"
```

## Building and testing

Run the Rust tests from the repository root:

```bash
cargo test
```

Build the Java Agent and run its test suite:

```bash
cd bus_test
./build.sh
```

Keep runtime-specific claims reproducible. A successful unit or integration test
is not the same as verified live Minecraft gameplay.

## Making changes

1. Create a branch from the latest default branch.
2. Keep changes focused and explain the reason for them.
3. Add or update tests for behavior that is being changed or introduced.
4. Update directly related documentation when status or usage changes.
5. Run the smallest relevant test suite, then the broader suite when practical.
6. Check the diff and remove temporary files or local runtime artifacts.

Use existing project patterns and preserve the fail-closed behavior of security,
authentication, placement, and mutation-related paths. Do not enable a mutation
feature or weaken validation as incidental cleanup.

## Pull requests

Include:

- A short summary of the change.
- The motivation and affected components.
- Commands run and their results.
- Runtime limitations or verification that could not be completed.
- Screenshots or logs when they help document UI or runtime behavior.

Mark experimental or unverified work clearly. Do not claim production readiness,
loader compatibility, or complete Minecraft interoperability unless it is
supported by reproducible evidence.

## Code of conduct

Be respectful, constructive, and technically precise. Critique code and
behavior, not people. Keep discussions focused on the project and avoid sharing
credentials, private world data, or unauthorized third-party assets.

## AI assistance acknowledgement

JVM Mod Combiner has benefited from AI-assisted research, implementation,
debugging, and documentation. The project gratefully acknowledges:

- **ChatGPT** , **Antigravity**  and **Claude** - core implementation and feature development
- **DeepSeek** and **Gemini** — debugging and problem-solving
- **GitHub Copilot (Copilot SDK in VS Code)** — HTML, Markdown, and code assistance

AI tools provide assistance, not project ownership or final technical approval.
Contributions and recommendations from AI tools are reviewed and verified by
project maintainers before inclusion.
