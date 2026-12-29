# JVM Mod Combiner


> 一个使用 Rust 和 Java 开发的跨 Loader 互操作研究项目。目标是通过隔离的运行环境和跨沙盒通信，让 Fabric 与 Forge/NeoForge 能够协同运行，而不依赖 Sinytra Connector。

> 请注意此项目是和ai合作完成的

>当前仍在积极开发；源码验证持续推进，真实 Minecraft 环境验证仍待完成

[English README](README.md) · [项目进度时间线](docs/progress.html) · [技术问题清单](Problems.zh.md) · [将来的困难](solve.zh.md) · [GitHub Discussions](https://github.com/hchunhei81-cyber/jvm-mod-combiner/discussions) · [待办路线图](TODO.zh.md)

---

## 项目背景

Minecraft 的模组生态被多个 Mod Loader 分割。

Fabric 与 Forge/NeoForge 在以下方面存在差异：

- Loader 初始化流程。
- ClassLoader 和 Classpath 结构。
- Mixin 集成机制。
- 事件系统与生命周期管理。
- 依赖解析机制。

现有跨 Loader 兼容方案，例如 [Sinytra Connector](https://github.com/Sinytra/Connector)，主要通过兼容层和转换机制，让不同生态中的模组能够协同工作。

JVM Mod Combiner 探索另一条技术路线：

**不直接把一个 Loader 的内部运行环境转换成另一个 Loader 的环境，而是尝试隔离各自的运行环境，并通过数据接口进行通信。**

长期目标是降低不同 Loader 之间的直接依赖，使跨 Loader 互操作不必深度绑定某一个 Loader 的内部实现。

这目前仍然是一个实验性研究方向，并不是成熟的模组兼容替代方案。

## 架构设计

### 目标架构

```text
                    Rust Microkernel
              (JVM 生命周期 / 沙盒编排)
                            |
                   跨沙盒数据接口
                            |
               +------------+------------+
               |                         |
         +-----v------+            +-----v------+
         | Sandbox A  |            | Sandbox B  |
         | Fabric     |            | Forge /    |
         | Loader     |            | NeoForge   |
         | + Mods     |            | + Mods     |
         +------------+            +------------+
```

项目目前围绕三个设计原则展开。

### 1. Microkernel（微内核）

Rust 负责：

- JVM 生命周期管理。
- Loader 沙盒编排。
- 依赖准备与 Classpath 构建。
- 跨沙盒通信基础设施。

尽可能避免让 Rust 内核直接依赖 Fabric 或 Forge/NeoForge 的内部实现。

### 2. Runtime Isolation（运行时隔离）

不同 Loader 应当拥有独立的类加载边界。

目前已经验证：

- 两个独立的 `URLClassLoader` 可以加载同名类。
- 两个 ClassLoader 加载的类可以表现出不同的行为。

但这不代表已经实现了两个真实 Minecraft Loader 在同一个 JVM 中完全隔离运行。

目前真实 Loader 的双端并行启动采用**独立 JVM 进程**。

### 3. Data-layer Interoperability（数据层互操作）

不同沙盒之间不应直接依赖对方的 Loader 内部对象，而应通过结构化数据交换游戏状态。

早期 DataBus 原型使用 TCP，JSON 路由已通过验证。当前 Fusion 工作区正将
传输切换为 macOS Unix 域套接字（UDS），使用内核提供的对端身份和父进程
授权的 role。新路径已通过源码与定向测试验证，但这些尚未提交的改动还没有
在真实 Fusion/Minecraft 会话中运行。

共享内存与真正的 Zero-copy 数据传输仍然属于未来目标，并未完成。

---

## 项目进度

<badge color="warning">P2_ENGINEERING_VERIFIED · CONDITIONAL_PRODUCTION_CERTIFIED（2026-12-29）· 真实游戏联调待完成</badge>

> **最新里程碑快照（2026-12-29）：**
> - **已认证里程碑**：`P2_ENGINEERING_VERIFIED` + `CONDITIONAL_PRODUCTION_CERTIFIED`（Plan B：30m 与 2h Soak 已验证；8h Soak 为 `SKIPPED_BY_POLICY`）。
> - **Post-P2 Phases 1–3**：产品完整性、UX 工作流与集成验证已通过（`reports/fusion_50_product_completion_acceptance.json`：A–F 共 50/50 工作流 `PASS`）。
> - **Stages 10–14 与 S6**：运维、可观测性、协议兼容性、发布候选及 S6 安全审计/发布门禁均已验证（见 `reports/stage10`–`stage14`、`reports/s6_final_security_certification.json`）。
> - **Stage 15 Java Agent 桥接（`docs/stage15_status.md`）**：世界进入方块对齐、床/门双格方块偏移解析、`ContainerSyncBridge`、`CombatDropSyncBridge` 已达到 `MOCK_VERIFIED`；真实双 JVM Minecraft 1.21.4 游戏会话仍为 `NOT_YET_REAL_GAME_VERIFIED`。
> - **待完成与 fail-closed 门禁**：Phase 4（安全加固与能力启用）尚未开始；真实 Create JAR 校准（`API`、`字节码`、`运行时`）为 `PENDING`；所有高危变更门禁保持禁用（`Real AX Mutation = 0`、`Real GUI Input Injection = DISABLED`、`Real Cross-Process Mech Exec = DISABLED`、`Mod JAR Mutation = 0`、`Global Mutation Gate = DISABLED`、`DualWindowAxExecutor = DISABLED`、`transaction_ready = false`）。

### 已验证的功能

主要测试环境为 macOS + Apple Silicon + Temurin JDK 21。

- [x] Rust 通过 JNI 启动嵌入式 JVM。
- [x] Rust 调用 Java 静态方法并获取返回值。
- [x] Rust 通过 `URLClassLoader` 动态加载外部 JAR。
- [x] 两个独立 `URLClassLoader` 加载同名类，并产生不同的行为。
- [x] Rust JNI 成功启动 Minecraft 1.21.4 + Fabric Loader，主菜单、纹理和音频系统正常初始化。
- [x] Rust 曾通过独立 JVM 进程成功启动 NeoForge 21.1.191 / Minecraft 1.21.1。当前启动器源码目标为 NeoForge 21.4.161 / Minecraft 1.21.4；新目标仍需单独验证。
- [x] Rust 成功启动 Forge 1.21.4（54.1.22）并进入早期加载界面。
- [x] 根据本地 Minecraft 安装信息动态组装依赖与 Classpath。
- [x] 在当前测试配置下，通过 `fabric.gameJarPath` 让 Fabric 正确识别 Minecraft Game JAR。
- [x] Fabric 1.21.4 与 NeoForge 1.21.1 可以在同一台机器上通过独立 JVM 进程同时运行。
- [x] 已验证早期 Rust TCP DataBus 原型和 JSON 路由。
- [ ] 当前 Fusion UDS DataBus 源码加入父进程 role 授权、内核对端身份、
  有界消息和受保护状态发布方规则；真实 Fusion 验证仍待完成。
- [x] Fabric 与 NeoForge Java Agent 可以使用不同身份向 DataBus 注册。
- [x] 已经验证 `hello` / `ack` JSON 消息的跨沙盒路由。
- [x] Rust 可以通过 JVM 启动参数注入 Java Agent。
- [x] Java Agent 的 `ClassFileTransformer` 成功观察到由 Fabric `KnotClassLoader` 加载的类。
- [x] Fabric 可以通过反射获取本地玩家的坐标与移动状态。
- [x] Fabric 玩家状态消息已经通过 Rust DataBus 发送到 NeoForge。
- [x] NeoForge Java Agent 可以找到 `Minecraft` 单例、`ClientLevel` 和 `LocalPlayer`。
- [x] 已经实现 NeoForge `RemotePlayer` 镜像注入的 PoC 路径。
- [x] Fabric 心跳超时后的初始镜像移除已通过运行时验证。
- [x] Fabric 重新进入世界后的初始镜像重建已通过运行时验证。
- [x] Rust DataBus 源码会拒绝非 Fabric 注册客户端发布受保护的玩家和怪物状态消息。
- [x] Rust Window Manager 与 Java Bridge 可注册 Fabric、Forge、NeoForge JVM 进程；测试覆盖注册、重连、拒绝及按 PID 关联窗口。
- [x] 已实现 macOS 只读屏幕窗口发现和可选的只读辅助功能 API 检查；该检查需要用户授予 macOS 辅助功能权限。
- [x] Fusion 直接持有 NeoForge Java 子进程；只有当前监督轮次确认存活的子进程 PID 才能用于窗口注册关联。
- [x] 只读 Control UDS dry-run 路径已实现，服务端执行 deadline 贯穿窗口发现与 AX inspection，并限制 AX 消息等待及目标标题几何读取。
- [x] Window Manager 使用 macOS 内核提供的 PID 和 audit token 验证本地 Java Bridge 对端；Loader、role、protocol 和注册 PID 也会分别校验。当前 Fusion DataBus 使用独立的父进程授权 UDS role 与内核对端凭证；只有历史 TCP 原型采用客户端自报名称。
- [x] 已实现只读显示器发现、拓扑分析、窗口布局规划和 Control UDS dry-run；dry-run 会重新验证存活子进程/窗口关联，并将有界 deadline 贯穿窗口发现与 AX inspection。
- [x] Fusion 通过本地 Unix socket 提供只读进程/窗口快照和有界日志；只读终端 UI 可查看进程、窗口、诊断和日志。
- [x] Placement Manifest v2 定义确定性、带完整性保护的模组部署计划，并严格校验路径和来源。
- [x] 部署实现可暂存并发布文件，部署前后会重新校验来源；补偿式回滚只删除实际发布的同一 inode。
- 既有基线：361 项 Rust 单元测试和 9 项部署清单 CLI 集成测试通过。当前定向检查：10 项 DataBus 测试、5 项代次/Agent 一致性测试、1 项已打包 Agent HELLO 集成测试通过；Java 源码编译通过。真实 Fusion/Minecraft 行为仍待验证。

### 正在开发

- [ ] 重新构建并打包仅接收端 Java Agent。
- [ ] 运行时验证 Rust DataBus 的非 Fabric 状态消息拒绝逻辑及发送端连接保持。
- [ ] 在真实运行中验证父进程授权 UDS role 绑定/撤销、拒绝且不转发、正常传输及连接保持。
- [ ] 更完善的玩家身份和实体生命周期管理。
- [ ] 增加协议版本、模式校验、序列号和过期状态拒绝。
- [ ] 验证断开、重连和世界切换恢复。
- [ ] 改善高延迟和丢包条件下的同步。
- [ ] 重新打包并运行时测试已提交的敌对生物接收、镜像及 ACK/重试实现。
- [ ] 实现可靠的敌对生物移除消息，并验证重连和世界切换恢复。
- [ ] 在真实 Fusion 会话中运行终端 UI 并验证诊断/日志 IPC；性能页面目前没有真实指标来源。
- [ ] 使用真实 Minecraft 窗口验证只读窗口发现、Control UDS 行为和辅助功能权限流程。
- [ ] 解决此前部分修改后回滚失败的问题，并完成可信进程实例身份/事务授权审查。窗口修改和回滚代码仍暂存于 fail-closed 的 `WindowMutationDisabled` Gate 后。
- [ ] 研究窗口嵌入/合成以及 Windows/Linux 窗口支持。

Control 客户端对连接后的请求读写使用 2 秒绝对预算；标准 Unix socket
`connect()` 本身不受该超时约束。服务端 dry-run 使用独立的 5 秒 deadline。
deadline 检查可以阻止后续阶段，但无法取消已经执行中的 AX 系统调用。
窗口控制目前严格只读：`window-apply` 会在不修改窗口的情况下退出，
旧的 `window-restore` 命令已停用。

**当前源码说明：** 当前 Java Agent 源码位于 [`java_agent/`](java_agent/)，打包脚本生成
`target/combiner-agent.jar`。工作区源码加入 UDS 握手/重连、协议和 Agent 身份字段、
session/authority epoch 标记、玩家状态合并、实体生成/更新与 ACK，以及尚待验证的
`monster_remove` 草案。怪物采样受距离和数量限制，因此从采样集合中消失不能可靠地证明实体已死亡或卸载。
Java 源码编译通过，现有已打包 Agent 的 HELLO 集成测试也通过；仍需从当前源码重建正式 JAR，
并在 Minecraft 中验证完整运行流程。

[`terminal-ui/`](terminal-ui/) 中的终端 UI 通过本地只读接口读取诊断快照和日志。
性能页面目前只是占位内容，因为 Rust 内核和 JVM 尚未发布真实性能指标。
Swift overlay 工作分为两部分：本地集成脚手架定义了窗口数据模型和带授权令牌的命令协议，
但当前入口不会创建或显示原生 `NSWindow`，也不会执行窗口操作；另有独立的 AppKit 原型
验证了原生透明窗口行为，但尚未集成到 Fusion。

### 独立 Swift Overlay 原型（Phase 1）

macOS AppKit 原型位于 [`swift/Sources/Overlay/main.swift`](swift/Sources/Overlay/main.swift)，
用于在集成到 Rust Window Manager 和 Minecraft 窗口之前验证原生 overlay 功能：

- 透明、无边框且无阴影的 `NSWindow`。
- 浮动窗口层级。
- 默认鼠标穿透，可通过 `--no-passthrough` 关闭。
- 动态调整窗口位置和大小。
- 支持在收到 `SIGINT`/`SIGTERM` 时干净退出，也可设置定时关闭。

在仓库根目录使用 `swiftc` 直接编译：

```bash
swiftc -O -framework AppKit swift/Sources/Overlay/main.swift -o /tmp/jvm-overlay-proto
```

运行 Phase 1 自测：

```bash
/tmp/jvm-overlay-proto --self-test
```

运行交互式 overlay，五秒后自动关闭（也可按 `Ctrl+C`）：

```bash
/tmp/jvm-overlay-proto --x 200 --y 200 --width 520 --height 300 --duration 5
```

独立原型的说明另见 [`swift/README.md`](swift/README.md)。

### 尚未实现

- [ ] 真正的 Zero-copy / Shared-memory DataBus。
- [ ] 在同一个 JVM 中完整隔离运行真实 Fabric 与 Forge/NeoForge Loader。
- [ ] 通用模组互操作。
- [ ] 自动 Mixin 冲突解决。
- [ ] 完整的跨 Loader 事件转换。
- [ ] Windows 和 Linux 的生产级兼容性验证。

**注意：** 当前的玩家同步只是概念验证。它并不代表已经实现完整的模组兼容，也不代表不同 Minecraft 版本之间拥有完全一致的游戏行为。

---

## PoC 与验证截图

以下截图分别展示项目不同阶段的实验结果，并不代表整个项目已经达到生产可用状态。

### 1. Fabric Loader 启动 — Minecraft 1.21.4

Rust 通过 JNI 启动 Fabric，成功渲染 Minecraft 主菜单。

![Rust JNI 启动 Minecraft 1.21.4 + Fabric](photos/image.png)

### 2. NeoForge 启动 — Minecraft 1.21.1

Rust 通过独立 JVM 进程启动 NeoForge。

![Rust 启动 NeoForge](photos/image2.png)

### 3. 双沙盒并行启动

Fabric 1.21.4 与 NeoForge 1.21.1 在同一台机器上通过不同 JVM 进程并行运行。

![Dual Sandbox Launch Proof](photos/image3.png)

### 4. DataBus 路由 — IPC 原型

Rust 微内核在早期原型中通过 TCP 路由层转发注册客户端消息。当前 Fusion 使用 macOS
私有 UDS、父进程授权 role 和内核对端凭证；该路径仍需真实运行时验证。

![Cross-Sandbox IPC Routing](photos/image4.png)

### 5. Runtime Bytecode Instrumentation

Rust 在 JVM 启动参数中注入 Java Agent。

Java Agent 使用 `ClassFileTransformer` 观察 Fabric `KnotClassLoader` 加载的类。

示例日志：

```text
[BusAgent:fabric] premain
[BusAgent:fabric] MC-CLIENT: net/minecraft/client/main/Main loader=KnotClassLoader
[BusAgent:fabric] MC-CLIENT: net/minecraft/client/ClientBrandRetriever loader=KnotClassLoader
```

### 6. Fabric 玩家状态提取

Fabric 沙盒通过反射获取本地玩家的实时状态，包括坐标和旋转信息。

![Fabric 玩家状态提取](photos/image5.png)

### 7. Fabric → NeoForge 状态同步

Fabric 通过当前 Fusion UDS DataBus 发送玩家状态。

NeoForge 成功接收并解析同步消息。

![NeoForge 接收玩家状态](photos/image6.png)

### 8. 跨沙盒实体镜像

通过反射在 NeoForge 的 `ClientLevel` 中注入 PoC `RemotePlayer`。

镜像实体可以根据 Fabric 发送的状态进行更新。

![Cross-Sandbox Entity Mirroring](photos/image7.png)

> 不同 Minecraft 版本和世界种子可能产生不同的地形。玩家坐标一致并不代表世界生成结果相同。

### 9. Forge 1.21.4 启动

Rust 成功启动 Forge 1.21.4（54.1.22），并进入早期加载界面。

![Rust 启动 Forge 1.21.4](photos/image8.png)

---

## 快速开始

### 环境要求

- Rust stable 工具链（1.85+；项目使用 Rust 2024 edition）。
- 推荐 JDK 21。
- 本地 Minecraft 安装及对应 Loader 文件。
- 当前主要验证环境为 macOS，Windows 和 Linux 尚需进一步测试。

### 克隆仓库

```bash
git clone https://github.com/hchunhei81-cyber/jvm-mod-combiner.git
cd jvm-mod-combiner
```

### 配置 Java

macOS + Temurin 21 示例：

```bash
export JAVA_HOME=$(/usr/libexec/java_home -v 21)
```

### 编译与运行

```bash
cargo build
cargo run
```

默认模式运行基础 JVM 和 ClassLoader 隔离测试。

预期输出：

```text
=== Rust JVM Fusion Kernel: Sandbox Isolation Test ===
[Sandbox A] I am from Sandbox A!
[Sandbox B] I am from Sandbox B!
[OK] If you see A and B above, sandbox isolation is working!
```

---

## 运行模式

所有模式目前都处于实验阶段，可能出现崩溃或版本兼容问题。

### Fabric

```bash
cargo run -- --mode fabric
```

启动配置好的 Fabric 环境。

### Forge

```bash
cargo run -- --mode forge
```

启动配置好的 Forge 环境。

### NeoForge

```bash
cargo run -- --mode neoforge
```

启动配置好的 NeoForge 环境。

### Fusion

```bash
cargo run -- --mode fusion
```

尝试并行启动 Fabric 与 NeoForge，并通过 Rust DataBus 建立跨沙盒通信。

> Fusion 模式目前不稳定。两个真实 Minecraft 环境使用独立 JVM 进程运行，尚未成为一个统一的可玩 Minecraft 客户端。

### DataBus 测试

```bash
cargo run -- --mode bus-test
```

启动独立 UDS DataBus。目前需要 macOS 内核对端凭证支持，不会监听
`127.0.0.1:25565`。

---

## 已知问题

当前技术问题与调查记录请查看 [Problems.md](problems.md)。

主要挑战包括：

- 真实 Loader 的 ClassLoader 隔离。
- JPMS 与 ModLauncher 启动要求。
- Mixin 兼容性和字节码转换顺序。
- Minecraft 版本映射差异。
- 玩家身份和实体生命周期同步。
- 网络重连与状态一致性。

---

## 为什么不使用 Sinytra Connector？

[Sinytra Connector](https://github.com/Sinytra/Connector) 是一个成熟的兼容性项目，目标是让 Fabric 模组能够在 Forge/NeoForge 环境中运行。

JVM Mod Combiner 探索不同的架构：

不直接转换一个 Loader 的内部环境，而是尝试隔离不同 Loader 的运行环境，并通过受控的数据接口连接它们。

这种方案可能带来的优势：

- 减少对 Loader 内部实现的直接依赖。
- 独立管理不同 Loader 的生命周期。
- 建立明确的通信边界。
- 更灵活地实现游戏状态同步。

但隔离也带来了新的挑战。跨 Loader 的实体同步、事件语义、世界状态、渲染和模组行为，远远比传输玩家坐标复杂。

本项目研究的是这些问题，而不是宣称已经解决它们。

---

## 开发路线图

### Phase 1 — Runtime Foundation

- [x] Rust / JNI 集成。
- [x] 基础 `URLClassLoader` 隔离。
- [x] Fabric 启动。
- [x] Forge / NeoForge 启动实验。

### Phase 2 — Sandbox Communication

- [x] 历史 Rust TCP DataBus 原型及 JSON 路由。
- [x] 早期 TCP 原型的具名客户端注册。
- [x] JSON 消息路由。
- [x] Java Agent 集成。
- [x] 当前 Fusion 源码使用父进程授权 UDS role 和内核对端凭证。
- [ ] 在真实会话中验证 role 撤销、发送端连接保持和消息路由。

### Phase 3 — Game-state Synchronization

- [x] Fabric 玩家状态提取。
- [x] Fabric → NeoForge 消息传递。
- [x] NeoForge 玩家发现。
- [x] NeoForge 远程玩家注入原型。
- [x] 当前源码在路由前拒绝未授权的玩家和怪物状态消息。
- [ ] 从 `java_agent/` 重建 `target/combiner-agent.jar`。
- [ ] 在真实运行中验证 UDS role 授权/撤销、拒绝不转发和正常消息传输。
- [ ] 验证 DataBus 断开和重连生命周期。
- [ ] 改进实体身份、生命周期和过期状态处理。
- [ ] 添加插值与同步质量控制。
- [ ] 重新构建并运行时验证当前源码中的实体接收、镜像和 ACK/重试。
- [ ] 用权威 despawn 语义替换基于采样集合消失的 `monster_remove` 草案。

同步模型有意采用非对称设计：Fabric 发布权威玩家/实体状态，NeoForge 接收状态并维护远程镜像。
当前工作区为消息增加 session 和 authority epoch 标记，并加入版本化 Agent HELLO，
上报 Agent JAR 哈希及 NeoForge 代次/清单哈希。身份检查已有定向源码测试覆盖；
完整 Fusion 启动、重连和真实 Minecraft 行为仍待验证。明确定义的反向请求、诊断或交互
并不意味着 NeoForge 可以成为权威状态发布方。

### Phase 4 — Interoperability

- [ ] 玩家身份与生命周期协议。
- [ ] 实体同步。
- [ ] 物品栏与交互同步。
- [ ] 事件与能力系统桥接。
- [ ] Mixin 冲突解决策略。

### Phase 5 — Architecture and Portability

- [ ] Shared-memory / Zero-copy DataBus。
- [ ] 同一 JVM 中的真实 Loader 隔离。
- [ ] 动态依赖解析。
- [x] 实现本地窗口注册、PID 关联和 macOS 窗口观察。
- [ ] 使用真实窗口验证 macOS 只读发现，并解决此前部分修改后回滚失败的问题。
- [ ] 在进程实例身份、授权和真实恢复行为得到独立验证前，保持公开窗口修改 Gate 关闭。
- [ ] 窗口嵌入/合成以及双 Minecraft 窗口实测。
- [ ] Windows / Linux 验证。
- [ ] 性能和稳定性测试。

---

## 参与贡献

目前这是一个个人研究项目。

欢迎提交 Bug、测试结果和技术讨论。

如果你正在测试本项目，欢迎在 [GitHub Discussions](https://github.com/hchunhei81-cyber/jvm-mod-combiner/discussions) 的 **Showcase / Test Results** 分类发布测试结果。

建议提供：

- 操作系统和 CPU 架构。
- JDK 发行版与版本。
- Minecraft 版本。
- Loader 名称及版本。
- 相关模组列表。
- 运行日志和截图。
- 可复现问题的操作步骤。

尤其欢迎 Windows 和 Linux 用户提供测试结果，以帮助后续跨平台开发。

## License

BSD 3-Clause。详见 [LICENSE](LICENSE)。
