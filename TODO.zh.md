# JVM Mod Combiner — 开发路线图（TODO.md）

> 本路线图跟踪项目已验证的成果、当前工程任务和长期开发目标。
>
> 项目目前仍处于实验性原型阶段。当前首要目标是在尝试更广泛的模组兼容性之前，先建立可靠的跨 Loader 通信。

---

## 🟢 已完成

### 1. Minecraft Loader 启动

- [x] **Fabric 1.21.4**
  - 已通过基于 Rust 的启动器成功启动 Fabric Loader。
  - 主菜单成功渲染。
  - 声音引擎和纹理已初始化。
  - 已在 macOS ARM64 和 Temurin JDK 21 上验证。

- [x] **NeoForge 1.21.1**
  - 已通过 Rust 管理的子进程成功启动 NeoForge。
  - 已绕过官方启动器限制，并解决主要的 BootstrapLauncher 初始化问题。
  - 主菜单成功渲染。
  - 已验证能够检测到已安装的模组。

- [x] **Forge 1.21.4 实验性启动**
  - 实验期间已成功进入 Forge 早期加载界面。
  - 已调查并充分绕过 ModLauncher 初始化和依赖路径问题，证明具备实验性启动能力。
  - 完整游戏稳定性和完整启动器集成仍需分别验证。

### 2. Rust JNI 和 ClassLoader 隔离

- [x] 通过 Rust 和 JNI 初始化嵌入式 JVM。
- [x] 从 Rust 调用 Java 静态方法并获取返回值。
- [x] 通过 `URLClassLoader` 动态加载外部 JAR 文件。
- [x] 验证隔离的 ClassLoader 可以加载同名类，且不会共享类定义。
- [x] 将 Rust 启动器确立为进程级编排层。

### 3. Java Agent 和运行时插桩

- [x] 通过 JVM 启动参数注入 Java Agent。
- [x] 执行 Agent 的 `premain()` 入口点。
- [x] 使用 `Instrumentation` 和 `ClassFileTransformer` 观察 Fabric `KnotClassLoader` 加载的类。
- [x] 验证对 Minecraft 相关类的运行时拦截。

### 4. Rust DataBus — IPC 原型

- [x] 验证早期 TCP DataBus 原型和 JSON 路由。
- [x] 在 Rust 中实现当前 Fusion 使用的 Unix 域套接字（UDS）DataBus。
- [x] socket 仅允许所属用户访问，并要求父进程预先授权 role/PID。
- [x] 将授权绑定到内核对端凭证及进程启动时间/PID 版本身份。
- [x] 拒绝客户端自报身份字段，以及非 Fabric 对端发布的受保护状态。
- [x] 限制活动连接、消息大小和每个对端的输出队列。
- [x] 定向测试覆盖路由、发送方身份、不授权连接、撤销及空闲连接连续性。
- [ ] 重新构建正式 Agent JAR，并用真实 Loader 进程验证 Fusion 的 UDS 生命周期。

### 5. 跨沙盒玩家状态同步

- [x] 通过运行时反射发现 Fabric Minecraft 实例。
- [x] 读取 Fabric 玩家的位置和旋转角度。
- [x] 解析经过测试的运行时所需的 Minecraft 混淆方法。
- [x] 通过早期 Rust TCP DataBus 原型发送玩家移动数据。
- [x] 在 NeoForge 沙盒中接收并解析移动消息。
- [x] 在不依赖传入移动消息的情况下，独立发现 NeoForge Minecraft 单例。
- [x] 检测 NeoForge `ClientLevel` 和 `LocalPlayer` 是否就绪。
- [x] 向 NeoForge 客户端世界注入镜像 `RemotePlayer`。
- [x] 使用收到的 Fabric 移动数据更新镜像实体。

**当前状态：** 初始的单向 Fabric 到 NeoForge 玩家状态管线和 `RemotePlayer` 注入已作为概念验证功能通过测试。心跳超时清理和镜像重建也已完成初步运行时验证。

Fabric 是玩家状态的唯一权威发布方。NeoForge 作为仅接收端客户端运行。此原型并不代表完整的游戏玩法等效性或通用跨 Loader 兼容性。

### 窗口管理原型

- [x] 通过 Java Agent 向 Rust Window Manager 注册 Fabric、Forge 和 NeoForge JVM 进程。
- [x] 测试注册、重连、明确拒绝和管理器端客户端清理。
- [x] 由 Fusion 直接持有 NeoForge Java 子进程；仅将当前监督轮次确认存活的子进程 PID 用于注册关联。
- [x] 子进程轮询错误时 fail-closed，并清除过期监控快照。
- [x] 使用 macOS 内核提供的 PID/audit token 验证本地 Java Bridge 对端。
- [x] 当前 Fusion UDS DataBus 使用父进程授权的进程身份；与早期 TCP 注册模型分开记录。
- [x] 实现只读 macOS 窗口发现、精确 AX 身份匹配、目标标题几何过滤、32 个窗口上限和 500ms AX 消息超时。
- [x] 实现只读显示器发现/拓扑、布局规划和 Control UDS dry-run，并保留对端身份检查；500ms 请求读取预算、5 秒服务端执行 deadline 贯穿 dry-run 与 AX inspection。
- [x] 对连接后的客户端请求读写设置 2 秒绝对 deadline。标准 Unix socket `connect()` 本身不受该超时约束。
- [x] 事务和快照基础设施保持暂存状态；公开 Mutation Gate 仍关闭并返回 `WindowMutationDisabled`。`window-apply` 已禁用，旧 `window-restore` 命令已停用。
- [ ] 使用真实 Minecraft 窗口验证只读发现、Control UDS 行为和辅助功能权限流程。
- [ ] 完成可信进程实例身份与事务授权审查后，才考虑任何窗口修改路径。
- [ ] 单独解决并验证部分修改后回滚失败事件；当前只读路径并未解决该问题。
- [ ] 补充候选窗口 AX 属性读取/解码错误的逐项诊断；当前部分 inspection 路径仍会压缩单个候选的错误。
- [ ] 将窗口排列/嵌入的交互设计与基础位置修改分开评估。
- [ ] 添加 Windows 和 Linux 支持。

### 部署清单与应用

- [x] 增加带确定性排序和 SHA-256 来源元数据的 Placement Manifest v2。
- [x] 加强清单路径校验，拒绝路径穿越、符号链接、重复条目和来源替换。
- [x] 对已验证部署计划实现基于文件描述符的暂存与发布。
- [x] 实现补偿式回滚；发布后目标 inode 若被替换，回滚拒绝删除替换后的文件。
- [x] 增加持久化 Apply Journal，并通过源码测试覆盖中断及部分发布事务的恢复。
- [ ] 将部署应用/回滚接入完整操作流程，并独立验证真实恢复行为。

### 只读诊断与操作界面

- [x] 通过本地 diagnostics Unix socket 发布进程/窗口快照。
- [x] 将 Fusion 和子进程输出写入有界日志环形缓冲区，并通过本地日志 socket 提供游标、缺口和淘汰统计。
- [x] 增加只读终端 UI，包含 Dashboard、Processes、Windows、Diagnostics 和 Logs 页面。
- [ ] 在真实 Fusion 会话中运行终端 UI，验证本地 IPC 生命周期；性能视图目前显示指标不可用。

### 实验性 Swift Overlay 脚手架

- [x] 本地 Swift 源码包含模型级 Overlay Manager、命令校验、带版本/令牌校验的 IPC，以及有界 Unix socket 服务端。
- [ ] 决定是否将该原型纳入正式仓库；若保留，增加可重复的构建和测试目标。
- [ ] 单独完成安全与交互审查后，再实现原生窗口创建/显示并连接 Fusion；当前 Swift 入口不执行原生窗口操作。

---

## 🟡 高优先级

### 6. 强制执行单向玩家状态权威模型

**目标：** 将 Fabric 设为唯一权威玩家状态发布方，并确保 NeoForge 仅接收数据。

- [x] 将 Fabric 确立为唯一权威玩家状态来源。
- [x] 从已编辑的 NeoForge 监视器源码中移除活动的 `sampleNeoForgePlayer(player)` 调用。
- [x] Rust DataBus 源码拒绝非 Fabric 注册客户端发布受保护的玩家和怪物状态消息。
- [x] 增加 protocol-v2 Agent HELLO：包含 loader、session、authority epoch、进程身份、Agent 版本/build 与 JAR SHA-256；测试覆盖 HELLO 解析及 loader 不匹配拒绝。
- [x] 在源码中将 NeoForge HELLO 与预期代次 ID、manifest SHA-256 比对。
- [ ] 从当前 `java_agent/` 源码重新构建 `target/combiner-agent.jar` 并核对内容。
- [ ] 通过真实 Fusion 会话运行时验证 role 授权及受保护状态拒绝。
- [ ] 确认真实拒绝行为不会断开发送端，且消息不会到达任何接收端。
- [ ] 保留明确授权的反向消息类型，例如交互请求和诊断消息。
- [ ] 使用重新构建的 Agent 验证 Fabric 到 NeoForge 的玩家状态传递。
- [ ] 测试重新连接和最新玩家状态传输。
- [ ] 添加协议版本控制、时间戳、序列号和会话代次。
- [ ] 拒绝过时或不属于当前会话的玩家状态更新。
- [ ] 验证未经授权的消息无法绕过发送方授权策略。

### 7. 稳定远程玩家镜像

- [ ] 将临时实体 ID 分配方式替换为防冲突策略。
- [ ] 维护远程玩家 UUID 与镜像实体之间的稳定映射。
- [ ] 源玩家断开连接时移除镜像实体。
- [ ] 处理世界变更和维度切换。
- [ ] 防止重新连接后出现重复镜像实体。
- [ ] 添加插值和平滑处理，减少可见的移动抖动。
- [ ] 处理缺失区块和未加载的实体区域。
- [ ] 验证世界重新加载期间的实体生命周期行为。

### 8. 完成敌对生物同步原型

当前 `java_agent/` 工作区源码在 Fabric 客户端线程采样生物实体，并按距离和数量限制采样范围，发送带序列号的生成/更新状态。NeoForge 源码处理镜像创建/更新与 ACK；Fabric 也有在实体离开当前采样集合时发出 `monster_remove` 的初步路径。由于集合受距离和数量限制，离开集合并不能证明实体已真正消失。源码编译通过，仍需重新打包和真实世界验证。

- [x] 在有界附近采样中按 UUID 发现并采样 Fabric 生物实体。
- [x] 从 Fabric 源码发送初始 `monster_spawn` 和变化后的 `monster_update`。
- [x] 提交 NeoForge 怪物生成/更新接收与实体镜像源码。
- [x] 提交基于序列号的 ACK/重试源码。
- [x] 增加初步的 `monster_remove` 消息路径。
- [ ] 将基于采样集合消失的判断替换为权威 despawn/移除语义。
- [ ] 重新构建当前 Java Agent 源码并确认 JAR 内容。
- [ ] 运行时验证消息送达、镜像生命周期、ACK/重试、世界切换和重连恢复。
- [ ] 验证断连、重连和新状态恢复。

当前源码仍是端到端实现草案，而非已验证功能。虽然已有 `monster_remove` 消息，但目前由采样集合变化触发，可能把超出距离/数量上限误判为移除，不能视为可靠 despawn 检测。

### 9. 重构 Rust 启动器

- [x] 提取共享 NeoForge Java 命令构建器，并由 Fusion 直接持有启动后的 Java 子进程。
- [x] 跟踪 Fabric 和 NeoForge 子进程；启动或轮询失败时 fail-closed 并清理已持有的子进程。

- [ ] 将剩余基于 Python 的启动器操作改写为 Rust。
  - 版本元数据解析。
  - 依赖发现。
  - JAR 验证。
  - 版本和架构筛选。
  - 依赖下载和缓存管理。

- [ ] 改进进程管理。
  - 定义 Fusion 父进程本身被终止时的优雅关闭行为。
  - 一个沙盒崩溃时保留有用日志。

- [ ] 整理构建产物和仓库结构。
  - 移除不必要的生成文件。
  - 改进 `.gitignore`。
  - 分离源代码、运行时资源和测试产物。
  - 确保文档与实际实现保持一致。

---

## 🔵 中优先级

### 10. DataBus 协议演进

早期 TCP DataBus 原型已经实现。当前 Fusion 使用认证 UDS 传输，消息约定仍需发展为可靠的版本化同步协议。

- [ ] 定义正式消息协议。
- [x] 增加协议版本与 Agent HELLO 身份字段。
- [x] Java 源码增加玩家/实体序列号与 session/authority epoch 字段。
- [x] 玩家状态增加时间戳，HELLO 加入 NeoForge 代次/manifest 身份。
- [ ] 转发前验证消息模式。
- [ ] 安全处理格式错误的消息。
- [x] 限制消息大小、客户端数量和每个对端的输出队列。
- [ ] 增加速率限制和协议级背压策略。
- [ ] 添加心跳超时检测。
- [ ] 添加结构化诊断和流量统计。
- [x] 源码增加玩家/实体同步计数器和世界 ID。
- [ ] 在真实会话中验证 DataBus 统计及真实性能遥测。

### 11. 同步玩家坐标以外的内容

**目标：** 从玩家镜像逐步扩展到共享游戏状态。

- [ ] 实体发现和实体身份映射。
- [ ] 实体位置、旋转、速度和基本状态同步。
- [ ] 实体生成和移除事件。
- [ ] 基本生命值和伤害状态同步。
- [ ] 选定的物品栏和装备状态。
- [ ] 方块状态同步。
- [ ] 容器和 GUI 交互请求。
- [ ] 维度和世界元数据同步。

**重要说明：** 这些功能必须循序渐进地引入。同步实体的视觉状态，并不意味着其 AI、物理、物品栏或模组专属行为也会自动同步。

### 12. Mixin 和运行时兼容性

- [ ] 调查不同 Mixin 环境导致的冲突。
- [ ] 明确多个 Loader 修改同一类时的归属规则。
- [ ] 开发转换兼容性注册表。
- [ ] 在应用转换前检测不兼容的转换。
- [ ] 调查基于优先级的转换策略。
- [ ] 将基于 ASM 的字节码转换和合并作为长期研究方向进行评估。

**设计约束：** 不要假设同一个 Minecraft 类经两个独立环境转换后可以安全合并。必须考虑转换顺序、注入点、目标方法签名和 Loader 生命周期。

### 13. 依赖解析

- [ ] 实现完整的 Minecraft 版本清单解析器。
- [ ] 根据版本 JSON 解析依赖，而不是复制整个 `libraries/` 目录。
- [ ] 遵循操作系统和架构规则。
- [ ] 将原生库与普通 JAR 依赖分开处理。
- [ ] 在可用时使用官方哈希验证下载的文件。
- [ ] 根据版本和校验和缓存依赖。
- [ ] 检测不同 Loader 之间的依赖版本冲突。

---

## 🟣 低优先级／长期研究

### 14. 跨平台支持

- [ ] **macOS**
  - 继续验证 Apple Silicon。
  - 改进原生库发现。
  - 处理 macOS 首线程要求。

- [ ] **Windows**
  - 支持发现 `java.exe`。
  - 支持 `%APPDATA%` 下的 Minecraft 目录。
  - 处理 Windows 原生库和进程管理。

- [ ] **Linux**
  - 支持标准 Minecraft 目录布局。
  - 处理 Linux LWJGL 原生库。
  - 调查 X11 和 Wayland 行为。

- [ ] 统一不同平台上的路径处理和 JVM 参数生成。

### 15. 渲染和窗口集成

- [x] 初步实现 Loader 进程注册、基于 PID 的窗口关联、macOS 窗口发现/辅助功能检查，以及源码级位置/尺寸事务。
- [ ] 使用实际 Minecraft 窗口和 macOS 权限验证窗口发现。
- [ ] 解决并安全验证部分修改和回滚失败；不得假设恢复成功。
- [ ] 调查如何将两个 Minecraft 窗口作为统一的用户体验进行管理。
- [ ] 研究原生窗口嵌入和叠加方案。
- [ ] 评估平台专用窗口合成方案。
- [ ] 只有在进程和游戏玩法同步层稳定后，才研究共享渲染资源。

**限制：** 源码已有位置/尺寸修改，但一次真实部分修改未能成功回滚。真实恢复仍未解决；窗口嵌入/合成也尚未实现。**优先级：** 可靠的游戏玩法同步优先于跨进程 GPU 共享。

### 16. 高级模组兼容性

- [ ] 调查 Fabric API 和 NeoForge API 的互操作性。
- [ ] 设计跨 Loader 能力抽象。
- [ ] 研究物品栏、能量、流体和方块实体状态适配器。
- [ ] 调查针对不受支持的模组方块和机器的代理表示。
- [ ] 探索对远程沙盒对象转发 GUI 请求。
- [ ] 评估原生库互操作方面的限制。

### 17. 旧版本支持

- [ ] 重新评估 Forge 1.16.5 支持。
- [ ] 测试从 Windows 虚拟机提取的依赖。
- [ ] 确定能否在 macOS 上可靠复现旧版 Forge 启动流程。
- [ ] 如果维护成本过高，应将 1.16.5 记录为不受支持，而不是以牺牲较新版本的稳定性为代价。

---

## 开发顺序

计划的实现顺序如下：

1. 重新构建并打包当前 Java Agent 源码。
2. 在真实运行中验证父进程授权 UDS role 绑定/撤销、拒绝且不转发、正常传输及连接保持。
3. 使用打包后的 Agent 验证 Fabric 到 NeoForge 的玩家状态传递。
4. 测试心跳超时、镜像移除/重建和玩家状态重连恢复。
5. 运行时验证已提交的敌对生物接收、镜像和 ACK/重试。
6. 用权威 despawn 语义替换基于采样集合消失的 `monster_remove` 草案，并进行端到端测试。
7. 稳定实体身份、生命周期管理和故障恢复。
8. 添加协议版本控制、时间戳、序列号和会话代次。
9. 将同步扩展到更多实体和基本游戏状态。
10. 重构依赖解析和 NeoForge 启动编排。
11. 调查 Mixin 兼容性和跨 Loader API 适配器。
12. 扩展平台支持并研究高级模组兼容性。

---

## 工程原则

开发过程中将遵循以下原则：

- **先隔离：** 尽可能保持 Loader 内部实现彼此隔离。
- **先数据，后行为：** 先同步明确状态，再尝试同步任意模组逻辑。
- **异步通信：** 一个沙盒不得在等待另一个沙盒时阻塞自身渲染或游戏循环。
- **游戏线程安全：** Minecraft 世界和实体操作必须在相应的客户端游戏线程上执行。
- **逐步验证：** 扩展协议之前，必须独立测试每项新增同步功能。
- **避免过早优化：** 当前 Fusion 使用私有 UDS。只有性能分析发现实际瓶颈后，才应考虑共享内存和零拷贝传输。
- **如实描述兼容性：** Loader 成功启动或实体镜像成功，并不能证明任意模组都能正确共存。

---

## 当前开发重点

<badge color="success">既有验证基础</badge>

Rust/JNI 启动、Loader 启动实验、Java Agent 初始化、早期 TCP 路由原型和
Fabric 到 NeoForge 的初始玩家镜像仍是已建立的里程碑。

<badge color="success">已验证里程碑 · 2026-12-29</badge>

项目已达到 `P2_ENGINEERING_VERIFIED` 与 `CONDITIONAL_PRODUCTION_CERTIFIED`（Plan B：30m 与 2h Soak 已验证；8h Soak 为 `SKIPPED_BY_POLICY`）。Post-P2 Phases 1–3 已验证（`reports/fusion_50_product_completion_acceptance.json`：A–F 共 50/50 工作流 `PASS`）。Stages 10–14（运维、可观测性、兼容性、发布候选、安全审计）以及 S6 安全审计/发布门禁均已验证（见 `reports/stage10`–`stage14`、`reports/s6_final_security_certification.json`）。

Stage 15 Java Agent 桥接（`docs/stage15_status.md`）——世界进入方块对齐（`WorldBlockReconcileHelper`）、床/门双格方块偏移解析、`ContainerSyncBridge` 与 `CombatDropSyncBridge`——均已通过确定性自测达到 `MOCK_VERIFIED`；真实双 JVM Minecraft 1.21.4 游戏会话验证仍为 `NOT_YET_REAL_GAME_VERIFIED`。

<badge color="warning">早期 Fusion UDS 快照 · 2026-12-15</badge>

Fusion 当前源码将 TCP 总线替换为 macOS 私有 UDS。父进程授权和内核对端凭证
将 role 绑定到预期进程实例。Agent HELLO v2 上报协议/build/JAR 身份、session
和 authority epoch；NeoForge 还上报不可变模组代次 ID 与 manifest 哈希。代次准备
会校验各 JAR 的 SHA-256、隔离可变配置/存档目录，并使用跨进程锁。此快照的定向验证：
10 项 DataBus 测试、5 项代次/Agent 一致性测试、1 项已打包 Agent HELLO 集成测试通过；
`java_agent/` 源码全部编译通过。本轮没有从源码重建现有正式 JAR，也没有运行真实
Fusion/Minecraft 会话。

最新源码增加了 Placement Manifest v2、SHA-256 完整性元数据、已校验的文件描述符相对部署、精确 inode 安全的补偿回滚，以及持久化 Apply Journal 和已通过源码测试的中断事务恢复。完整操作流程及在真实 mods 目录中的恢复仍未验证；公开窗口修改工作流也仍保持禁用。

当前 `java_agent/` 工作区源码包含 NeoForge 怪物接收/镜像与 ACK/重试，以及初步的
`monster_remove` 路径；采样集合的范围/数量限制可能造成误移除，因此语义仍需修正并在
Minecraft 中验证。DataBus 已有基于进程凭证的授权源码，真实 Fusion 流程仍待运行验证。
窗口管理原型的真实 Minecraft 验证和窗口集成仍待完成。

<badge color="warning">下一个里程碑</badge>

1. 使用真实双 JVM Minecraft 1.21.4 会话验证 Stage 15 桥接（`WorldBlockReconcileHelper`、床/门配对同步、`ContainerSyncBridge`、`CombatDropSyncBridge`）。
2. 完成真实 Create JAR 校准（`REAL_CREATE_API_COMPATIBILITY`、`REAL_CREATE_BYTECODE_CALIBRATION`、`REAL_CREATE_RUNTIME_COMPATIBILITY`，当前均为 `PENDING`）。
3. 在完成真实执行授权审查前，继续保持 Phase 4（安全加固与能力启用）及全部高危变更门禁关闭（`Real AX Mutation = 0`、`Real GUI Input Injection = DISABLED`、`Real Cross-Process Mech Exec = DISABLED`、`Mod JAR Mutation = 0`、`Global Mutation Gate = DISABLED`、`DualWindowAxExecutor = DISABLED`、`transaction_ready = false`）。
4. 从 `java_agent/` 重建并核对 `target/combiner-agent.jar`，通过真实 Fusion 运行验证发送方授权、拒绝/不转发、玩家同步和实体 ACK/重试。

玩家镜像 UUID 稳定性、维度/世界生命周期、过期状态拒绝，以及实时身份授权/撤销仍待完成。
窗口控制仍为带 deadline 的只读 Control/AX 路径；真实 AX 行为尚未验证，身份、授权和恢复
审查完成前继续保持 Mutation Gate 关闭。

> 当前的直接目标并非让每个 Fabric 模组都能与每个 NeoForge 模组兼容，而是构建一个可靠、可度量的基础，以便在此基础上继续实现更广泛的互操作。
