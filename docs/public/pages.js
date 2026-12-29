(() => {
  "use strict";

  const common = {
    en: {
      skip: "Skip to main content",
      docs: "Documentation",
      overview: "Overview",
      problems: "Problems & solutions",
      todo: "TODO",
      progress: "Progress",
      github: "GitHub ↗",
      languageLabel: "Language",
      themeLabel: "Toggle theme",
      menuLabel: "Open menu",
      light: "LIGHT",
      dark: "DARK",
      rustLink: "Rust DataBus source",
      agentLink: "Java Agent source",
      mobLink: "CombinerBusAgent source",
    },
    zh: {
      skip: "跳转到主要内容",
      docs: "文档导航",
      overview: "项目概览",
      problems: "问题与解决方案",
      todo: "待办事项",
      progress: "最新进展",
      github: "GitHub ↗",
      languageLabel: "语言",
      themeLabel: "切换主题",
      menuLabel: "打开菜单",
      light: "浅色",
      dark: "深色",
      rustLink: "Rust DataBus 源码",
      agentLink: "Java Agent 源码",
      mobLink: "MonsterSync 源码",
    },
  };

  const translations = {
    progress: {
      en: {
        documentTitle: "Project Progress — JVM Mod Combiner",
        metaDescription:
          "Current JVM Mod Combiner progress, implementation status, and latest source update.",
        eyebrow: "PROJECT STATUS",
        pageTitle: "Progress & latest update",
        pageIntro:
          "A source-based snapshot of verified work, current implementation, and the next validation steps.",
        latestStatus: "LATEST UPDATE · 2026-12-29",
        latestTitle: "Stages 10–14 & S6 certified; Stage 15 bridges MOCK_VERIFIED",
        latestText:
          "P2_ENGINEERING_VERIFIED and CONDITIONAL_PRODUCTION_CERTIFIED (Plan B: 30m & 2h soak verified; 8h soak SKIPPED_BY_POLICY). Post-P2 Phases 1–3 pass (50/50 workflows A–F). Stages 10–14 (operations, observability, compatibility, release candidate, security audit) and S6 security/release gates are verified. Stage 15 Java Agent bridges (block reconciliation, paired bed/door offsets, container sync, combat/drop sync) are MOCK_VERIFIED; live dual-JVM MC 1.21.4 gameplay and real Create JAR calibration remain pending. All high-risk mutation gates stay closed.",
        branchLabel: "Implementation snapshot:",
        branchText:
          "Fusion, window orchestration, mod_engine, Swift overlay, terminal UI, and Stage 15 Java Agent bridges are in place. All high-risk mutation gates stay disabled (Real AX Mutation = 0, Real GUI Input Injection = DISABLED, Real Cross-Process Mech Exec = DISABLED, Mod JAR Mutation = 0, Global Mutation Gate = DISABLED, DualWindowAxExecutor = DISABLED, transaction_ready = false). Real execution authorization and Phase 4 have not started.",
        verifyLabel: "Verification status:",
        verifyText:
          "Verified: P2/Plan B (30m & 2h soak), Post-P2 Phases 1–3 (50/50 workflows PASS), Stages 10–14, S6 security/release gates, and Stage 15 deterministic self-tests (MOCK_VERIFIED). Pending: live dual-JVM MC 1.21.4 gameplay for Stage 15 bridges, real Create JAR calibration (API/bytecode/runtime), and Phase 4 capability enablement.",
        doneStatus: "Verified foundation",
        doneTitle: "Capabilities already established",
        doneIntro:
          "Verified test-harness milestones remain distinct from live Minecraft behavior that still needs testing.",
        done1: "Rust/JNI launcher and Java Agent initialization",
        done2: "Fabric and NeoForge startup experiments, plus experimental Forge startup",
        done3: "Historical TCP routing prototype; current Fusion DataBus uses private macOS UDS",
        done4: "Fabric-to-NeoForge player-state and RemotePlayer proof of concept",
        done5:
          "Window Manager/Java bridge tests, kernel peer identity checks, direct NeoForge child ownership, live-child association, and read-only macOS discovery",
        done6:
          "Read-only process/window diagnostics and bounded log sockets; terminal UI type-checks",
        done7:
          "Placement manifest v2, descriptor-relative apply/rollback, and journaled interrupted-apply recovery with integrity and inode-safety tests",
        workStatus: "Committed source · live runtime test pending",
        workTitle: "Committed implementation requiring validation",
        workIntro:
          "Current Java source includes entity receive/ACK/retry and Agent HELLO v2, but the packaged Agent and live Minecraft behavior still need verification.",
        work1:
          "NeoForge parses monster_spawn/monster_update, creates or updates mirrors, and clears mob mirrors when a world change is observed.",
        work2:
          "NeoForge sends monster_ack after applying a message; Fabric tracks pending sequence-numbered states and retries until acknowledged.",
        work3:
          "Current Fusion source uses parent-authorized UDS roles, kernel peer credentials, and process-instance checks; targeted tests pass, but live behavior remains unverified.",
        nextStatus: "Next steps",
        nextTitle: "Build, test, then complete lifecycle",
        next1: "Run live dual-JVM Minecraft 1.21.4 E2E verification for Stage 15 bridges (block reconciliation, paired beds/doors, container sync, combat/drop sync).",
        next2: "Complete real Create JAR calibration (API, bytecode, and runtime compatibility currently PENDING).",
        next3: "Test monster ACK/retry behavior, world changes, disconnects, and reconnect recovery.",
        next4: "Replace the preliminary monster_remove signal with authoritative despawn semantics; sampling-range/cap absence is not proof of despawn.",
        next5: "Live-test parent-authorized UDS role binding/revocation, rejection without forwarding, normal delivery, and connection continuity.",
        next6:
          "Validate read-only window discovery, Control UDS, macOS Accessibility permission, and terminal UI IPC with live Fusion/Minecraft; keep mutation gated off.",
        next7:
          "Resolve the partial-apply/failed-rollback incident before considering any window setter.",
        next8:
          "Connect placement apply/recovery to the complete operator workflow and validate recovery in a real mods directory.",
        scopeLabel: "Scope:",
        scopeText:
          "A source implementation or successful launcher startup is not end-to-end verification or general cross-loader mod compatibility.",
        roadmapLink: "Development roadmap (TODO.md)",
        problemsLink: "Problems & solutions",
        architectureLink: "Proposed architecture (solve.md)",
        rustLink: "Rust DataBus source",
        agentLink: "Java Agent source",
        mobLink: "MonsterSync source",
        footerText: "Experimental research project · Rust × JVM · Minecraft 1.21.4",
        footerLink: "Development TODO →",
      },
      zh: {
        documentTitle: "项目进展 — JVM Mod Combiner",
        metaDescription: "JVM Mod Combiner 当前进度、实现状态与最新源码更新。",
        eyebrow: "项目状态",
        pageTitle: "项目进度与最新更新",
        pageIntro: "基于源码整理已验证成果、当前实现和下一步验证工作。",
        latestStatus: "最新更新 · 2026-12-29",
        latestTitle: "Stages 10–14 与 S6 已认证；Stage 15 桥接达到 MOCK_VERIFIED",
        latestText:
          "项目已达到 P2_ENGINEERING_VERIFIED 与 CONDITIONAL_PRODUCTION_CERTIFIED（Plan B：30m 与 2h Soak 已验证；8h Soak 为 SKIPPED_BY_POLICY）。Post-P2 Phases 1–3 通过（A–F 共 50/50 工作流）。Stages 10–14（运维、可观测性、兼容性、发布候选、安全审计）以及 S6 安全/发布门禁均已验证。Stage 15 Java Agent 桥接（方块对齐、床/门配对偏移、容器同步、战斗与掉落物同步）已达到 MOCK_VERIFIED；真实双 JVM MC 1.21.4 游戏会话与真实 Create JAR 校准仍待完成。所有高危变更门禁保持关闭。",
        branchLabel: "实现状态：",
        branchText:
          "Fusion、窗口编排、mod_engine、Swift Overlay、终端 UI 与 Stage 15 Java Agent 桥接均已就绪。所有高危变更门禁保持禁用（Real AX Mutation = 0、Real GUI Input Injection = DISABLED、Real Cross-Process Mech Exec = DISABLED、Mod JAR Mutation = 0、Global Mutation Gate = DISABLED、DualWindowAxExecutor = DISABLED、transaction_ready = false）。真实执行授权与 Phase 4 尚未开始。",
        verifyLabel: "验证状态：",
        verifyText:
          "已验证：P2/Plan B（30m 与 2h Soak）、Post-P2 Phases 1–3（50/50 工作流 PASS）、Stages 10–14、S6 安全/发布门禁，以及 Stage 15 确定性自测（MOCK_VERIFIED）。待完成：Stage 15 桥接真实双 JVM MC 1.21.4 联调、真实 Create JAR 校准（API/字节码/运行时），以及 Phase 4 能力启用。",
        doneStatus: "已验证基础",
        doneTitle: "已建立的能力",
        doneIntro: "区分已通过测试程序验证的里程碑与仍待真实 Minecraft 验证的功能。",
        done1: "Rust/JNI 启动器与 Java Agent 初始化",
        done2: "Fabric 与 NeoForge 启动实验，以及 Forge 实验性启动",
        done3: "历史 TCP 路由原型；当前 Fusion DataBus 使用私有 macOS UDS",
        done4: "Fabric 到 NeoForge 玩家状态与 RemotePlayer 概念验证",
        done5: "Window Manager/Java Bridge 测试、内核对端身份校验、NeoForge 子进程直接所有权、存活子进程关联及只读 macOS 窗口发现",
        done6: "只读进程/窗口诊断与有界日志 socket；终端 UI 类型检查通过",
        done7: "Placement Manifest v2、基于文件描述符的应用/回滚，以及带完整性和 inode 安全测试的事务日志中断恢复",
        workStatus: "源码已提交 · 待真实运行时测试",
        workTitle: "已提交但仍需验证的实现",
        workIntro: "当前 Java 源码包含实体接收/ACK/重试与 Agent HELLO v2，但正式 Agent 和真实 Minecraft 行为仍待验证。",
        work1:
          "NeoForge 解析 monster_spawn/monster_update，创建或更新镜像，并在检测到世界变化时清理怪物镜像。",
        work2:
          "NeoForge 应用消息后发送 monster_ack；Fabric 跟踪带序列号的待确认状态，并在收到确认前重试。",
        work3:
          "当前 Fusion 源码使用父进程授权 UDS 角色、内核对端凭证和进程实例检查；定向测试通过，真实运行行为仍待验证。",
        nextStatus: "下一步",
        nextTitle: "先打包和测试，再补齐生命周期",
        next1: "使用真实双 JVM Minecraft 1.21.4 会话验证 Stage 15 桥接（方块对齐、床/门配对、容器同步、战斗与掉落物同步）。",
        next2: "完成真实 Create JAR 校准（API、字节码与运行时兼容性当前均为 PENDING）。",
        next3: "测试怪物 ACK/重试、世界切换、断开和重连恢复。",
        next4: "用权威 despawn 语义替换初步 monster_remove 信号；超出采样距离/数量上限不代表已 despawn。",
        next5: "在真实运行中验证父进程授权 UDS 角色绑定/撤销、拒绝且不转发、正常传输及连接连续性。",
        next6:
          "使用真实 Fusion/Minecraft 验证只读窗口发现、Control UDS、macOS 辅助功能权限和终端 UI IPC；继续保持窗口修改 Gate 关闭。",
        next7:
          "在考虑任何窗口 setter 前，先解决部分修改后回滚失败事件。",
        next8:
          "将部署应用/恢复接入完整操作流程，并在真实 mods 目录中验证恢复。",
        scopeLabel: "范围说明：",
        scopeText:
          "源码实现或成功启动加载器不等于端到端验证，也不代表通用跨加载器模组兼容。",
        roadmapLink: "开发路线图（TODO.md）",
        problemsLink: "问题与解决方案",
        architectureLink: "架构方案（solve.md）",
        rustLink: "Rust DataBus 源码",
        agentLink: "Java Agent 源码",
        mobLink: "MonsterSync 源码",
        footerText: "实验性研究项目 · Rust × JVM · Minecraft 1.21.4",
        footerLink: "开发待办 →",
      },
    },
    problems: {
      en: {
        documentTitle: "Problems & Solutions — JVM Mod Combiner",
        metaDescription:
          "Verified problems, implemented workarounds, and open engineering challenges in JVM Mod Combiner.",
        eyebrow: "ENGINEERING NOTES",
        pageTitle: "Problems & solutions",
        pageIntro:
          "A current, high-level view of what has been verified, what has a workaround, and what still needs implementation.",
        prototypeLabel: "Prototype status:",
        prototypeStatus:
          "Fabric and NeoForge startup, DataBus routing, and one-way player mirroring have reached verified prototype milestones. They do not establish general mod compatibility or complete gameplay synchronization.",
        p1Status: "Verified foundation",
        p1Title: "Starting isolated loader environments",
        p1Text:
          "The Rust launcher has started Fabric 1.21.4 and NeoForge 1.21.1 in tested configurations. Forge 1.21.4 has reached experimental startup, but full gameplay stability is a separate target. The current Rust NeoForge launch configuration targets NeoForge 21.4.161 / Minecraft 1.21.4; verify that configuration separately from the previously documented 1.21.1 run.",
        p1Approach:
          "<strong>Approach:</strong> Build loader-specific launch paths and resolve dependencies for each runtime instead of treating every loader as one interchangeable classpath.",
        p2Status: "Partly resolved",
        p2Title: "Dependency and classpath mismatches",
        p2Text:
          "Missing ASM/Mixin classes, game-provider discovery, LWJGL natives, and several tested launch-path issues have been addressed. A missing Netty class still requires verification against the exact runtime dependency graph.",
        p2Next:
          "<strong>Next:</strong> Complete manifest-based resolution, platform filtering, native handling, checksums, and conflict detection. Avoid broad library-directory scans.",
        p3Status: "Verified prototype",
        p3Title: "DataBus startup and basic routing",
        p3Text:
          "The early Rust TCP prototype registered named clients and routed JSON messages. Current Fusion source instead uses a private macOS UDS; binding the old TCP listener synchronously resolved its observed startup race.",
        p3Limit:
          "<strong>Limit:</strong> The current Fusion UDS associates peers with parent-authorized roles and process-instance credentials. Targeted rejection tests pass, but live delivery and revocation remain unverified; this is not yet a complete end-to-end protocol.",
        p4Status: "Source implemented · verify",
        p4Title: "One-way state policy and trusted identity",
        p4Text:
          "Fabric is the sole publisher for protected player/monster state types. Current Fusion source authorizes UDS peers using parent-provided role/PID data and kernel credentials, and returns <code>state_authority_violation</code> for unauthorized state before routing.",
        p4Remaining:
          "<strong>Remaining:</strong> Rebuild/package the Java Agent from <code>java_agent/</code> and live-test role binding/revocation, rejection without forwarding, normal delivery, and connection continuity.",
        p5Status: "Committed source · runtime pending",
        p5Title: "Hostile-mob synchronization",
        p5Text:
          "<code>java_agent/CombinerBusAgent.java</code> samples living Fabric entities within bounded range/count limits and sends spawn/update messages. NeoForge source applies mirrors and sends sequence-based ACKs; Fabric retries unacknowledged updates.",
        p5Incomplete:
          "<strong>Incomplete:</strong> The preliminary <code>monster_remove</code> path treats disappearance from a bounded sample as removal, so range/cap limits can be mistaken for despawn. The current Agent JAR and live clients have not been verified.",
        p6Status: "Stability work remains",
        p6Title: "Mirror identity and recovery",
        p6Text:
          "RemotePlayer mirroring is a proof of concept. Initial timeout cleanup and mirror recreation have been observed, but stable identity, duplicate prevention, world changes, and reconnection recovery still need systematic testing.",
        p6Direction:
          "<strong>Solution direction:</strong> Add stable UUID mapping, explicit lifecycle events, fresh-state recovery, and smoothing while keeping each game's tick loop independent.",
        p7Status: "Long-term design",
        p7Title: "Cross-loader behavior and compatibility",
        p7Text:
          "Matching coordinates does not make different versions, registries, mod APIs, or game logic equivalent. Arbitrary bytecode merging and native-code interception are not reliable universal solutions.",
        p7Direction:
          "<strong>Solution direction:</strong> Define a normalized, versioned state protocol; use loader-specific adapters and explicit compatibility integrations; keep unsupported objects as visual proxies where appropriate.",
        p8Status: "Unresolved",
        p8Title: "Legacy Forge 1.16.5 startup",
        p8Text:
          "The native macOS installer path encountered a hash mismatch, and the older FML/ModLauncher launch pipeline was not brought to a working client state. Substituting newer launch components proved unreliable.",
        p8Stance:
          "<strong>Current stance:</strong> Keep this as a separate, version-specific investigation; document it as unsupported if the maintenance cost outweighs the value.",
        p9Status: "Not a current target",
        p9Title: "Cross-process rendering and window composition",
        p9Text:
          "The prototype registers JVMs and observes window metadata on macOS. A read-only Control UDS dry-run now has bounded request and AX inspection stages, but position/size writes remain gated off. Embedding and composition are not implemented. Combining GPU resources across independent clients is platform-specific and adds driver, synchronization, and lifetime risks.",
        p9Direction:
          "<strong>Solution direction:</strong> Keep independent windows and prioritize reliable state synchronization. Consider platform-native composition only after core behavior is stable.",
        p10Status: "Unresolved · recovery unverified",
        p10Title: "Partial macOS window mutation and failed rollback",
        p10Text:
          "A real position/size operation partially changed a window, then failed verification. Rollback could not safely reacquire a matching Accessibility window, so recovery was not confirmed. CoreGraphics and Accessibility observations can differ during layout changes, and a title alone is not a reliable identity. The mutation gate now remains closed; read-only deadline and AX safeguards do not resolve this incident or authorize writes.",
        p10Direction:
          "<strong>Fix direction:</strong> Review trusted process-instance identity and transaction authorization, preserve specific API/read-back errors, and test partial-write and rollback failures without touching live windows. Keep the mutation gate closed until recovery is validated.",
        p11Status: "Source implemented · live workflow pending",
        p11Title: "Read-only diagnostics and bounded logs",
        p11Text:
          "Multi-process failures require process-specific state and output. Fusion now exposes read-only process/window snapshots and bounded child logs over local Unix sockets; the terminal UI displays dashboard, process, window, diagnostics, and log views. Type checks and unit tests do not establish live Fusion IPC behavior.",
        p11Limit:
          "<strong>Limit:</strong> Performance metrics are unavailable until real telemetry is published. The separate Swift overlay scaffold is not integrated and creates/displays no native window.",
        historyLink: "Detailed issue history (problems.md)",
        architectureLink: "Proposed architecture (solve.md)",
        todoLink: "See current TODO priorities →",
        footerText: "Experimental research project · Rust × JVM · Minecraft 1.21.4",
        footerLink: "Development TODO →",
      },
      zh: {
        documentTitle: "问题与解决方案 — JVM Mod Combiner",
        metaDescription: "JVM Mod Combiner 已验证的问题、临时方案与待解决的工程挑战。",
        eyebrow: "工程问题记录",
        pageTitle: "问题与解决方案",
        pageIntro: "汇总已验证的能力、已有的临时方案，以及仍待实现或验证的工作。",
        prototypeLabel: "原型状态：",
        prototypeStatus:
          "Fabric 与 NeoForge 启动、DataBus 路由和单向玩家镜像已达到原型验证里程碑。这并不代表通用模组兼容或完整的游戏状态同步。",
        p1Status: "基础能力已验证",
        p1Title: "启动隔离的模组加载器环境",
        p1Text:
          "Rust 启动器已在测试配置中启动 Fabric 1.21.4 与 NeoForge 1.21.1。Forge 1.21.4 已达到实验性启动阶段，但完整游戏稳定性仍需单独验证。当前 Rust 中的 NeoForge 启动配置目标为 NeoForge 21.4.161 / Minecraft 1.21.4，应与此前记录的 1.21.1 测试区分验证。",
        p1Approach:
          "<strong>处理方向：</strong> 为不同加载器构建各自的启动流程并解析对应依赖，不将它们视为可互换的单一类路径。",
        p2Status: "部分解决",
        p2Title: "依赖与类路径不匹配",
        p2Text:
          "缺少 ASM/Mixin 类、游戏提供程序发现、LWJGL 原生库以及若干启动路径问题已得到处理。缺少 Netty 类的问题仍需根据实际运行时依赖图验证。",
        p2Next:
          "<strong>后续：</strong> 完善基于版本清单的依赖解析、平台筛选、原生库处理、校验和冲突检测，避免扫描整个库目录。",
        p3Status: "原型已验证",
        p3Title: "DataBus 启动与基础路由",
        p3Text:
          "早期 Rust TCP 原型支持客户端注册和 JSON 消息路由；在启动 accept 线程前同步绑定监听器，解决了该原型的启动竞态。当前 Fusion 源码改用私有 macOS UDS。",
        p3Limit:
          "<strong>限制：</strong> 当前 Fusion UDS 将对端关联到父进程授权角色和进程实例凭证。定向拒绝测试已通过，但真实传输和授权撤销仍待验证；端到端协议尚未完成。",
        p4Status: "源码已实现 · 待验证",
        p4Title: "单向状态策略与可信身份",
        p4Text:
          "Fabric 是受保护玩家/怪物状态消息的唯一发布方。当前 Fusion 源码使用父进程提供的 role/PID 和内核 UDS 凭证授权对端，并在路由前对未授权状态返回 <code>state_authority_violation</code>。",
        p4Remaining:
          "<strong>待完成：</strong> 从 <code>java_agent/</code> 重建并打包 Java Agent；在真实运行中验证角色绑定/撤销、拒绝且不转发、正常传输和连接连续性。",
        p5Status: "源码已提交 · 待运行时测试",
        p5Title: "敌对生物同步",
        p5Text:
          "<code>java_agent/CombinerBusAgent.java</code> 在限定距离和数量范围内采样 Fabric living entity，并发送生成/更新消息。NeoForge 源码应用实体镜像并发送序列 ACK；Fabric 对未确认更新重试。",
        p5Incomplete:
          "<strong>尚未完成：</strong> 初步 <code>monster_remove</code> 路径将有界采样集合中实体消失视为移除，可能把超出距离/数量上限误判为 despawn。当前 Agent JAR 和真实客户端尚未验证。",
        p6Status: "仍需稳定化",
        p6Title: "镜像身份与恢复",
        p6Text:
          "RemotePlayer 镜像仍是概念验证。已观察到初始超时清理和镜像重建，但稳定身份、防重复、世界切换和重连恢复仍需系统测试。",
        p6Direction:
          "<strong>解决方向：</strong> 增加稳定 UUID 映射、明确的生命周期事件、新状态恢复和移动平滑，同时保持各游戏 tick 循环独立。",
        p7Status: "长期设计",
        p7Title: "跨加载器行为与兼容性",
        p7Text:
          "坐标相同不代表不同版本、注册表、模组 API 或游戏逻辑等价。任意字节码合并和原生代码拦截都不是可靠的通用方案。",
        p7Direction:
          "<strong>解决方向：</strong> 定义规范化且带版本的状态协议，使用加载器专属适配器和明确的兼容集成；必要时将不支持的对象表示为视觉代理。",
        p8Status: "尚未解决",
        p8Title: "旧版 Forge 1.16.5 启动",
        p8Text:
          "macOS 原生安装流程遇到哈希不匹配，旧版 FML/ModLauncher 启动链路也未能进入可用客户端。替换为较新的启动组件并不可靠。",
        p8Stance:
          "<strong>当前处理：</strong> 将其作为独立的版本专项调查；若维护成本高于价值，则记录为不支持。",
        p9Status: "当前非目标",
        p9Title: "跨进程渲染与窗口合成",
        p9Text:
          "当前原型可注册 JVM 并在 macOS 观察窗口元数据。只读 Control UDS dry-run 已加入有界请求与 AX inspection 阶段，但位置/尺寸写入仍被 Gate 禁用。窗口嵌入和合成尚未实现。在独立客户端间共享 GPU 资源具有平台差异，并增加驱动、同步和资源生命周期风险。",
        p9Direction:
          "<strong>解决方向：</strong> 保留独立窗口并优先保证状态同步可靠。核心行为稳定后，再考虑平台原生窗口合成。",
        p10Status: "尚未解决 · 恢复未验证",
        p10Title: "macOS 窗口修改部分生效与回滚失败",
        p10Text:
          "一次真实位置/尺寸操作只改变了部分窗口几何信息，随后验证失败。回滚无法安全地重新找到匹配的 Accessibility 窗口，因此恢复未获确认。布局变化期间 CoreGraphics 与 Accessibility 的观察可能不同步，标题也不足以单独确认窗口身份。Mutation Gate 现保持关闭；只读 deadline 和 AX 保护措施不能解决该事件，也不授权写入。",
        p10Direction:
          "<strong>修复方向：</strong> 审查可信进程实例身份与事务授权，保留具体 API/读回错误，并通过不触碰真实窗口的测试覆盖部分写入和回滚失败。恢复得到验证前保持 Mutation Gate 关闭。",
        p11Status: "源码已实现 · 真实流程待验证",
        p11Title: "只读诊断与有界日志",
        p11Text:
          "多进程故障需要分别查看进程状态和输出。Fusion 现通过本地 Unix socket 提供只读进程/窗口快照和有界子进程日志；终端 UI 提供 Dashboard、Processes、Windows、Diagnostics 和 Logs 页面。类型检查和单元测试不能证明真实 Fusion IPC 流程正常。",
        p11Limit:
          "<strong>限制：</strong>接入真实遥测前，性能指标不可用。另有 Swift overlay 脚手架尚未集成，也不会创建或显示原生窗口。",
        historyLink: "详细问题记录（problems.md）",
        architectureLink: "架构方案（solve.md）",
        todoLink: "查看当前待办优先级 →",
        footerText: "实验性研究项目 · Rust × JVM · Minecraft 1.21.4",
        footerLink: "开发待办 →",
      },
    },
    todo: {
      en: {
        documentTitle: "Development TODO — JVM Mod Combiner",
        metaDescription:
          "JVM Mod Combiner development progress and upcoming engineering milestones.",
        eyebrow: "DEVELOPMENT TRACKER",
        pageTitle: "Progress & TODO",
        pageIntro:
          "Completed work and the next implementation steps, summarized from the project roadmap.",
        statusLabel: "Current status:",
        statusText:
          "P2_ENGINEERING_VERIFIED and CONDITIONAL_PRODUCTION_CERTIFIED (2026-12-29). Post-P2 Phases 1–3 (50/50 workflows A–F), Stages 10–14, and S6 security/release gates are verified. Stage 15 Java Agent bridges (block reconciliation, paired bed/door offsets, container sync, combat/drop sync) are MOCK_VERIFIED; live dual-JVM MC 1.21.4 gameplay, real Create JAR calibration, and Phase 4 remain pending. All high-risk mutation gates stay closed.",
        doneStatus: "Completed / verified",
        doneTitle: "Prototype foundation",
        doneIntro: "Verified achievements recorded in the project roadmap.",
        done1: "Rust/JNI launch and Java invocation",
        done2: "Fabric 1.21.4 and NeoForge 1.21.1 tested in isolated JVMs",
        done3: "Forge 1.21.4 experimental early-loading startup",
        done4: "Java Agent initialization and runtime class observation",
        done5: "Historical TCP routing prototype; current Fusion DataBus uses private macOS UDS",
        done6: "Fabric player-state publishing and NeoForge RemotePlayer mirror proof of concept",
        done7: "Initial timeout cleanup and mirror recreation runtime verification",
        authorityStatus: "Implemented in source · verify",
        authorityTitle: "Validate one-way state authority",
        authorityIntro:
          "Fabric remains the sole authoritative publisher for player and monster state. Current Fusion source binds UDS peers to parent-authorized roles and kernel process credentials; targeted tests pass, but live behavior remains unverified.",
        authority1: "Current source rejects unauthorized player_move and monster-state messages before routing",
        authority2: "Live-test parent-authorized UDS role binding and revocation",
        authority3: "Rebuild/package Java Agent sources from java_agent/",
        authority4: "Runtime-test rejection, no forwarding, and sender connection continuity",
        authority5: "Verify Fabric delivery using the packaged Agent",
        authority6: "Test reconnect and fresh authoritative state transmission",
        mobStatus: "Committed source · runtime pending",
        mobTitle: "Validate entity synchronization and removal",
        mobIntro:
          "CombinerBusAgent.java samples living entities within bounded range/count limits. NeoForge source applies mirrors and ACKs; Fabric retries unacknowledged updates. The preliminary monster_remove signal can confuse sampling limits with despawn.",
        mob1: "Fabric-side entity discovery and state sampling by UUID",
        mob2: "Replace sample-disappearance with authoritative despawn semantics",
        mob3: "NeoForge spawn/update parsing and mirror application (source implemented)",
        mob4: "Sequence-based monster ACK/retry path (source implemented)",
        mob5: "Runtime-test mirror lifecycle, world transitions, ACK/retries, and reconnects",
        laterStatus: "Following priorities",
        laterTitle: "Stabilize, then expand",
        later1: "Stable remote-player identity, collision-safe IDs, and duplicate prevention",
        later2: "World/dimension changes, disconnect cleanup, and mirror recovery",
        later3: "Versioned protocol, message validation, sequence numbers, and stale-state rejection",
        later4: "Heartbeat, reconnect resynchronization, rate limits, and message-size limits",
        later5: "Refactor launcher dependency resolution and child-process management",
        later6: "Expand beyond player coordinates through incremental entity/state adapters",
        later7: "Investigate Mixin compatibility, cross-platform support, and advanced mod integrations",
        windowStatus: "Read-only Control path implemented · mutation gate closed",
        windowTitle: "macOS read-only window control and recovery boundary",
        windowIntro:
          "Fusion owns the NeoForge Java child directly. A read-only Control UDS dry-run checks live child identity and carries deadlines through AX inspection. Transaction and rollback code remains staged behind a closed mutation gate; a previous partial mutation still has no confirmed recovery.",
        window1: "Test loader registration, reconnection, rejection, and client cleanup",
        window2: "Discover and associate on-screen macOS windows by PID (implementation/tests)",
        window3: "Fusion directly owns NeoForge Java; association uses child PIDs confirmed live in the current pass",
        window4: "Read-only Control UDS dry-run has server/client budgets and deadline-aware AX inspection",
        window5: "Validate read-only discovery, Control behavior, and macOS Accessibility permission with live Minecraft windows",
        window6: "Review trusted process-instance identity and transaction authorization before enabling any write",
        window7: "Resolve the partial-apply/failed-rollback incident; keep the mutation gate closed meanwhile",
        window8: "Investigate embedding/composition and Windows/Linux support separately",
        opsStatus: "Source implemented · live IPC pending",
        opsTitle: "Read-only diagnostics and operator UI",
        opsIntro:
          "Fusion publishes process/window snapshots and bounded logs over local Unix sockets. The terminal UI is read-only and reports performance metrics as unavailable.",
        ops1: "Publish process/window snapshots through the local diagnostics socket",
        ops2: "Capture bounded child logs with cursors and gap/eviction metadata",
        ops3: "Add dashboard, process, window, diagnostics, and log views",
        ops4: "Run the UI against Fusion and validate the full local IPC lifecycle",
        ops5: "Publish verified performance telemetry before exposing metric values",
        swiftStatus: "Experimental scaffold · not integrated",
        swiftTitle: "Local Swift overlay prototype",
        swiftIntro:
          "The Swift tree contains a model and IPC scaffold only; the current entry point creates and displays no native window and is not connected to Fusion.",
        swift1: "Type-check the overlay model, command protocol, and local socket server",
        swift2: "Decide whether to retain/package the prototype and add a reproducible test target",
        swift3: "Implement native window display and Fusion integration only after separate safety/UX review",
        scopeLabel: "Scope guard:",
        scopeText:
          "A successful loader launch or visual entity mirror does not mean arbitrary mods, inventories, combat, worlds, or game logic are synchronized.",
        roadmapLink: "Full development roadmap (TODO.md)",
        rustLink: "Rust DataBus source",
        agentLink: "Java Agent source",
        mobLink: "MonsterSync source",
        problemsLink: "Problems & solutions →",
        footerText: "Experimental research project · Rust × JVM · Minecraft 1.21.4",
        footerLink: "Problems & solutions →",
      },
      zh: {
        documentTitle: "开发待办 — JVM Mod Combiner",
        metaDescription: "JVM Mod Combiner 的开发进度与后续工程里程碑。",
        eyebrow: "开发进度跟踪",
        pageTitle: "进度与待办",
        pageIntro: "根据项目路线图整理的已完成工作和后续实现步骤。",
        statusLabel: "当前状态：",
        statusText:
          "项目已达到 P2_ENGINEERING_VERIFIED 与 CONDITIONAL_PRODUCTION_CERTIFIED（2026-12-29）。Post-P2 Phases 1–3（A–F 共 50/50 工作流）、Stages 10–14 与 S6 安全/发布门禁已验证。Stage 15 Java Agent 桥接（方块对齐、床/门配对偏移、容器同步、战斗与掉落物同步）已达到 MOCK_VERIFIED；真实双 JVM MC 1.21.4 游戏会话、真实 Create JAR 校准及 Phase 4 仍待完成。所有高危变更门禁保持关闭。",
        doneStatus: "已完成 / 已验证",
        doneTitle: "原型基础",
        doneIntro: "项目路线图中记录的已验证成果。",
        done1: "Rust/JNI 启动及 Java 方法调用",
        done2: "在独立 JVM 中测试 Fabric 1.21.4 与 NeoForge 1.21.1",
        done3: "Forge 1.21.4 实验性早期启动",
        done4: "Java Agent 初始化和运行时类观察",
        done5: "历史 TCP 路由原型；当前 Fusion DataBus 使用私有 macOS UDS",
        done6: "Fabric 玩家状态发布与 NeoForge RemotePlayer 镜像概念验证",
        done7: "初始超时清理和镜像重建的运行时验证",
        authorityStatus: "源码已实现 · 待验证",
        authorityTitle: "验证单向状态权威",
        authorityIntro:
          "Fabric 仍是玩家和怪物状态的唯一权威发布方。当前 Fusion 源码将 UDS 对端绑定到父进程授权角色和内核进程凭证；定向测试通过，真实运行行为仍待验证。",
        authority1: "当前源码在路由前拒绝未授权的 player_move 和怪物状态消息",
        authority2: "在真实运行中验证父进程授权 UDS 角色绑定和撤销",
        authority3: "从 java_agent/ 重新构建并打包 Java Agent",
        authority4: "运行时测试拒绝、不转发以及发送端连接保持",
        authority5: "使用打包后的 Agent 验证 Fabric 消息送达",
        authority6: "测试重连和最新权威状态传输",
        mobStatus: "源码已提交 · 待运行时测试",
        mobTitle: "验证实体同步与移除语义",
        mobIntro:
          "CombinerBusAgent.java 在限定距离和数量范围内采样 living entity。NeoForge 源码应用镜像并发送 ACK，Fabric 重试未确认更新。初步 monster_remove 信号可能把采样上限误判为 despawn。",
        mob1: "Fabric 端按 UUID 发现并采样实体状态",
        mob2: "以权威 despawn 语义替换采样集合消失判断",
        mob3: "NeoForge 生成/更新解析与镜像应用（源码已实现）",
        mob4: "带序列号的怪物 ACK/重试路径（源码已实现）",
        mob5: "运行时测试镜像生命周期、世界切换、ACK/重试和重连",
        laterStatus: "后续优先事项",
        laterTitle: "先稳定，再扩展",
        later1: "稳定远程玩家身份、防止实体 ID 冲突和重复实体",
        later2: "处理世界/维度切换、断开清理和镜像恢复",
        later3: "增加协议版本、消息校验、序列号和过期状态拒绝",
        later4: "增加心跳、重连同步、速率限制和消息大小限制",
        later5: "重构启动器依赖解析与子进程管理",
        later6: "通过渐进式实体/状态适配器扩展玩家坐标以外的同步",
        later7: "研究 Mixin 兼容性、跨平台支持和高级模组集成",
        windowStatus: "只读 Control 路径已实现 · Mutation Gate 关闭",
        windowTitle: "macOS 只读窗口控制与恢复边界",
        windowIntro:
          "Fusion 直接持有 NeoForge Java 子进程。只读 Control UDS dry-run 会检查存活子进程身份，并将 deadline 传入 AX inspection。事务和回滚代码仍暂存于关闭的 Mutation Gate 后；此前部分修改后回滚失败仍未确认恢复。",
        window1: "测试 Loader 注册、重连、拒绝及客户端清理",
        window2: "按 PID 发现并关联 macOS 屏幕窗口（实现/测试）",
        window3: "Fusion 直接持有 NeoForge Java；仅使用当前轮次确认存活的子进程 PID 关联",
        window4: "只读 Control UDS dry-run 具有服务端/客户端预算，并对 AX inspection 检查 deadline",
        window5: "使用真实 Minecraft 窗口验证只读发现、Control 行为和 macOS 辅助功能权限",
        window6: "启用任何写入前，审查可信进程实例身份与事务授权",
        window7: "解决部分修改后回滚失败事件；期间继续保持 Mutation Gate 关闭",
        window8: "分别研究窗口嵌入/合成以及 Windows/Linux 支持",
        opsStatus: "源码已实现 · 实时 IPC 待验证",
        opsTitle: "只读诊断与操作界面",
        opsIntro:
          "Fusion 通过本地 Unix socket 发布进程/窗口快照和有界日志。终端 UI 只读，性能指标目前显示为不可用。",
        ops1: "通过本地 diagnostics socket 发布进程/窗口快照",
        ops2: "采集有界子进程日志并提供游标、缺口/淘汰元数据",
        ops3: "增加 Dashboard、Processes、Windows、Diagnostics 和 Logs 页面",
        ops4: "使用 Fusion 运行 UI 并验证完整本地 IPC 生命周期",
        ops5: "发布经过验证的性能遥测后，再展示指标数值",
        swiftStatus: "实验性脚手架 · 尚未集成",
        swiftTitle: "本地 Swift overlay 原型",
        swiftIntro:
          "Swift 源码目前只有数据模型和 IPC 脚手架；当前入口不会创建或显示原生窗口，也没有连接 Fusion。",
        swift1: "对 overlay 模型、命令协议和本地 socket 服务端进行类型检查",
        swift2: "决定是否保留/打包原型，并增加可重复的测试目标",
        swift3: "完成独立安全/交互审查后，再实现原生窗口显示和 Fusion 集成",
        scopeLabel: "范围说明：",
        scopeText:
          "成功启动加载器或显示实体镜像，不代表任意模组、物品栏、战斗、世界或游戏逻辑已经同步。",
        roadmapLink: "完整开发路线图（TODO.md）",
        rustLink: "Rust DataBus 源码",
        agentLink: "Java Agent 源码",
        mobLink: "MonsterSync 源码",
        problemsLink: "问题与解决方案 →",
        footerText: "实验性研究项目 · Rust × JVM · Minecraft 1.21.4",
        footerLink: "问题与解决方案 →",
      },
    },
  };

  const page = document.body.dataset.page;
  const languageSelect = document.getElementById("pageLanguage");
  const themeToggle = document.getElementById("pageTheme");
  const nav = document.getElementById("pageNav");
  const menuToggle = document.getElementById("pageMenu");

  function setLanguage(language) {
    const dict = { ...common[language], ...translations[page][language] };
    document.documentElement.lang = language === "zh" ? "zh-CN" : "en";
    document.title = dict.documentTitle;
    document
      .querySelector('meta[name="description"]')
      .setAttribute("content", dict.metaDescription);
    document.querySelectorAll("[data-i18n]").forEach((element) => {
      const value = dict[element.dataset.i18n];
      if (value !== undefined) element.innerHTML = value;
    });
    document.querySelectorAll("[data-i18n-aria]").forEach((element) => {
      const value = dict[element.dataset.i18nAria];
      if (value !== undefined) element.setAttribute("aria-label", value);
    });
    languageSelect.value = language;
    localStorage.setItem("jvm-combiner-language", language);
  }

  const savedLanguage = localStorage.getItem("jvm-combiner-language");
  setLanguage(savedLanguage === "en" ? "en" : "zh");
  languageSelect.addEventListener("change", () => {
    setLanguage(languageSelect.value);
  });

  function setTheme(theme) {
    const light = theme !== "dark";
    document.body.classList.toggle("dark", !light);
    document.body.classList.toggle("light", light);
    themeToggle.textContent = light ? common[languageSelect.value].dark : common[languageSelect.value].light;
    localStorage.setItem("jvm-combiner-theme", light ? "light" : "dark");
    window.dispatchEvent(new CustomEvent("jmc:theme", { detail: { light } }));
  }

  setTheme(localStorage.getItem("jvm-combiner-theme") || "light");
  themeToggle.addEventListener("click", () => {
    setTheme(document.body.classList.contains("dark") ? "light" : "dark");
  });
  languageSelect.addEventListener("change", () => setTheme(document.body.classList.contains("dark") ? "dark" : "light"));

  menuToggle.addEventListener("click", () => {
    const open = nav.classList.toggle("is-open");
    menuToggle.setAttribute("aria-expanded", String(open));
  });
  nav.querySelectorAll(".nav-links a").forEach((link) =>
    link.addEventListener("click", () => {
      nav.classList.remove("is-open");
      menuToggle.setAttribute("aria-expanded", "false");
    }),
  );
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && nav.classList.contains("is-open")) {
      nav.classList.remove("is-open");
      menuToggle.setAttribute("aria-expanded", "false");
      menuToggle.focus();
    }
  });
})();
