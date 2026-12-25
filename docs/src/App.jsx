import { useEffect, useMemo, useRef, useState } from "react";
import { Theme } from "@astryxdesign/core/theme";
import { Badge } from "@astryxdesign/core/Badge";
import { Divider } from "@astryxdesign/core/Divider";
import { themes, defaultThemeSlug } from "./astryx-themes.js";
import { BlueprintCanvas } from "./components/BlueprintCanvas.jsx";
import { DataBusGame } from "./components/DataBusGame.jsx";
import { GooeyButton, GooeyFilterDefs } from "./components/GooeyButton.jsx";
import { COMMANDS, COPY, REPLAY_LINES } from "./data/indexContent.js";

const GITHUB_URL = "https://github.com/hchunhei81-cyber/jvm-mod-combiner";

export default function App() {
  const [lang, setLang] = useState(() => {
    const saved = localStorage.getItem("jvm-combiner-language");
    return saved === "en" ? "en" : "zh";
  });
  const [isWhiteprint, setIsWhiteprint] = useState(
    () => localStorage.getItem("jvm-combiner-theme") !== "dark",
  );
  const [menuOpen, setMenuOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [selectedNodeId, setSelectedNodeId] = useState("rust");
  const [replayIndex, setReplayIndex] = useState(0);
  const [replayState, setReplayState] = useState("idle");
  const [toastMsg, setToastMsg] = useState("");

  const timerRef = useRef(null);
  const toastRef = useRef(null);
  const archBtnRefs = useRef([]);
  const t = COPY[lang];

  useEffect(() => {
    document.documentElement.lang = lang === "zh" ? "zh-CN" : "en";
    localStorage.setItem("jvm-combiner-language", lang);
  }, [lang]);

  useEffect(() => {
    document.body.classList.toggle("dark", !isWhiteprint);
    document.body.classList.toggle("light", isWhiteprint);
    localStorage.setItem("jvm-combiner-theme", isWhiteprint ? "light" : "dark");
  }, [isWhiteprint]);

  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === "Escape" && menuOpen) setMenuOpen(false);
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [menuOpen]);

  useEffect(() => {
    if (replayState !== "playing") return;
    if (replayIndex >= REPLAY_LINES.length) {
      setReplayState("finished");
      return;
    }
    timerRef.current = setTimeout(() => {
      setReplayIndex((prev) => {
        const next = prev + 1;
        if (next >= REPLAY_LINES.length) setReplayState("finished");
        return next;
      });
    }, 420);
    return () => clearTimeout(timerRef.current);
  }, [replayState, replayIndex]);

  const filteredFeatures = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return t.features;
    return t.features.filter((f) =>
      `${f.title} ${f.desc} ${f.status} ${f.search}`.toLowerCase().includes(q),
    );
  }, [query, t.features]);

  const selectedNodeIndex = Math.max(
    0,
    t.nodes.findIndex((n) => n.id === selectedNodeId),
  );
  const selectedNode = t.nodes[selectedNodeIndex] || t.nodes[0];

  const handleSelectNodeIndex = (idx) => {
    const node = t.nodes[idx];
    if (!node) return;
    setSelectedNodeId(node.id);
    const btn = archBtnRefs.current[idx];
    if (btn) {
      btn.scrollIntoView({ block: "nearest", behavior: "smooth" });
    }
  };

  const handlePlay = () => {
    if (replayState === "finished") setReplayIndex(0);
    setReplayState("playing");
  };

  const handlePause = () => {
    if (replayState === "playing") setReplayState("paused");
  };

  const handleReset = () => {
    clearTimeout(timerRef.current);
    setReplayIndex(0);
    setReplayState("idle");
  };

  const handleCopy = async (cmd) => {
    try {
      await navigator.clipboard.writeText(cmd);
      setToastMsg(t.copied);
    } catch {
      setToastMsg(t.copyFailed);
    }
    clearTimeout(toastRef.current);
    toastRef.current = setTimeout(() => setToastMsg(""), 1800);
  };

  const replayHintText =
    replayState === "playing"
      ? t.playing
      : replayState === "paused"
        ? t.paused
        : replayState === "finished"
          ? t.finished
          : t.waiting;

  return (
    <Theme theme={themes[defaultThemeSlug]}>
      <div className="bp-shell">
        <GooeyFilterDefs />
        <a className="bp-skip" href="#main-content">
          {t.skip}
        </a>

        <header className={`bp-nav${menuOpen ? " is-open" : ""}`} id="top">
          <div className="bp-nav-inner">
            <a className="bp-brand" href="#top">
              JVM Mod Combiner
            </a>

            <div className="bp-nav-tools">
              <select
                id="language"
                className="bp-select"
                aria-label="Language"
                value={lang}
                onChange={(e) => setLang(e.target.value)}
              >
                <option value="zh">中文</option>
                <option value="en">English</option>
              </select>
              <button
                id="themeToggle"
                type="button"
                className="bp-ctrl-btn"
                onClick={() => setIsWhiteprint((prev) => !prev)}
              >
                {isWhiteprint ? t.themeWhiteprint : t.themeCyanotype}
              </button>
              <button
                id="menuToggle"
                type="button"
                className="bp-hamburger"
                aria-label="Toggle navigation menu"
                aria-expanded={menuOpen}
                onClick={() => setMenuOpen((prev) => !prev)}
              >
                <span />
                <span />
                <span />
              </button>
            </div>
          </div>

          <div className="bp-nav-drawer">
            <nav
              className="bp-nav-links bp-container"
              id="navLinks"
              aria-label="Primary"
            >
              <a href="#features" onClick={() => setMenuOpen(false)}>
                {t.navFeatures}
              </a>
              <a href="#architecture" onClick={() => setMenuOpen(false)}>
                {t.navArchitecture}
              </a>
              <a href="#demo" onClick={() => setMenuOpen(false)}>
                {t.navDemo}
              </a>
              <a href="#roadmap" onClick={() => setMenuOpen(false)}>
                {t.navRoadmap}
              </a>
              <a href="progress.html">{t.navProgress}</a>
              <a href="problems.html">{t.navProblems}</a>
              <a href="todo.html">{t.navTodo}</a>
              <a href="#start" onClick={() => setMenuOpen(false)}>
                {t.navStart}
              </a>
              <a href={GITHUB_URL} target="_blank" rel="noopener noreferrer">
                {t.navGithub}
              </a>
            </nav>
          </div>
        </header>

        <main id="main-content">
          {/* Hero: Corridor Grid with Non-Overlapping Framed Cyanotype 3D Elevation */}
          <section className="bp-hero">
            <div className="bp-container">
              <div className="bp-hero-grid">
                <div className="bp-hero-copy">
                  <h1 className="bp-h1">{t.heroTitle}</h1>
                  <p className="bp-lead">{t.heroDesc}</p>
                  <div className="bp-hero-actions">
                    <GooeyButton href="#architecture" label={t.explore} />
                    <a href="#demo" className="bp-btn">
                      {t.viewDemo}
                    </a>
                    <GooeyButton
                      href={GITHUB_URL}
                      label={t.viewSource}
                      target="_blank"
                      rel="noopener noreferrer"
                    />
                  </div>

                  <div className="bp-hero-specs">
                    {t.metrics.map((m) => (
                      <div key={m.value} className="bp-spec-cell">
                        <span className="bp-spec-val">{m.value}</span>
                        <span className="bp-spec-label">{m.label}</span>
                      </div>
                    ))}
                  </div>
                </div>

                <BlueprintCanvas
                  activeNode={selectedNodeId}
                  replayPlaying={replayState === "playing"}
                  isWhiteprint={isWhiteprint}
                  caption={t.figCaption}
                />
              </div>
            </div>
          </section>

          {/* 01 End-to-End Flow */}
          <section className="bp-section" id="data-flow">
            <div className="bp-container">
              <div className="bp-section-head">
                <h2 className="bp-h2">{t.flowTitle}</h2>
                <p className="bp-lead">{t.flowDesc}</p>
              </div>
              <div className="bp-flow-grid">
                {t.flowSteps.map((step) => (
                  <article
                    key={step.index}
                    className={`bp-flow-cell${step.active ? " bp-flow-cell-active" : ""}`}
                  >
                    <div className="bp-flow-top">
                      <span className="bp-num">{step.index}</span>
                      <Badge
                        label={step.status}
                        variant="neutral"
                      />
                    </div>
                    <h3 className="bp-h3">{step.title}</h3>
                    <p className="bp-body">{step.desc}</p>
                    <code className="bp-code">{step.code}</code>
                  </article>
                ))}
              </div>
              <div className="bp-dim" aria-hidden="true" />
              <p className="bp-meta">{t.flowFootnote}</p>
            </div>
          </section>

          {/* 02 Architecture Inspector */}
          <section className="bp-section bp-section-band" id="architecture">
            <div className="bp-container">
              <div className="bp-section-head">
                <h2 className="bp-h2">{t.archTitle}</h2>
                <p className="bp-lead">{t.archDesc}</p>
              </div>
              <div className="bp-arch-slider-bar">
                <span className="bp-num">
                  {selectedNode.index} / {String(t.nodes.length).padStart(2, "0")}
                </span>
                <input
                  type="range"
                  className="bp-arch-range"
                  min={0}
                  max={t.nodes.length - 1}
                  step={1}
                  value={selectedNodeIndex}
                  aria-label={t.archTitle}
                  onChange={(e) => handleSelectNodeIndex(Number(e.target.value))}
                />
                <span className="bp-meta">{selectedNode.title}</span>
              </div>

              <div className="bp-arch-grid">
                <div className="bp-arch-list">
                  {t.nodes.map((node, idx) => {
                    const active = node.id === selectedNode.id;
                    return (
                      <button
                        key={node.id}
                        ref={(el) => {
                          archBtnRefs.current[idx] = el;
                        }}
                        type="button"
                        className={`bp-arch-btn arch-node${active ? " is-active active" : ""}`}
                        data-node={node.id}
                        aria-pressed={active}
                        onClick={() => handleSelectNodeIndex(idx)}
                      >
                        <span className="bp-num">{node.index}</span>
                        <div>
                          <div className="bp-h3">{node.title}</div>
                          <div className="bp-meta">{node.sub}</div>
                        </div>
                      </button>
                    );
                  })}
                </div>

                <aside className="bp-arch-detail">
                  <span className="bp-num" id="detailEyebrow">
                    {selectedNode.index}
                  </span>
                  <h3 className="bp-h3" id="detailTitle">
                    {selectedNode.title}
                  </h3>
                  <p className="bp-body" id="detailText">
                    {selectedNode.detail}
                  </p>
                  <div className="bp-tag-row" id="detailTags">
                    {selectedNode.tags.map((tag) => (
                      <span key={tag} className="bp-tag">
                        {tag}
                      </span>
                    ))}
                  </div>
                  <Divider />
                  <p className="bp-meta">{t.archNote}</p>
                </aside>
              </div>
            </div>
          </section>

          {/* 03 Capabilities Drawing Register */}
          <section className="bp-section" id="features">
            <div className="bp-container">
              <div className="bp-section-head">
                <h2 className="bp-h2">{t.featuresTitle}</h2>
                <p className="bp-lead">{t.featuresDesc}</p>
              </div>

              <div className="bp-toolbar">
                <input
                  id="featureSearch"
                  type="search"
                  className="bp-search"
                  value={query}
                  placeholder={t.searchPlaceholder}
                  onChange={(e) => setQuery(e.target.value)}
                />
                <span className="bp-num" id="featureCount" aria-live="polite">
                  {t.featureCount(filteredFeatures.length, t.features.length)}
                </span>
              </div>

              <div className="bp-register" id="featureGrid">
                {filteredFeatures.map((item) => (
                  <article key={item.index} className="bp-register-row">
                    <span className="bp-num">{item.index}</span>
                    <div className="bp-register-body">
                      <h3 className="bp-h3">{item.title}</h3>
                      <p className="bp-body">{item.desc}</p>
                    </div>
                    <span className="bp-meta bp-register-status">
                      {item.status}
                    </span>
                  </article>
                ))}
              </div>
              {filteredFeatures.length === 0 && (
                <p className="bp-meta" id="emptyState">
                  {t.noResults}
                </p>
              )}
            </div>
          </section>

          {/* 04 Prototype Replay */}
          <section className="bp-section bp-section-band" id="demo">
            <div className="bp-container">
              <div className="bp-section-head">
                <h2 className="bp-h2">{t.demoTitle}</h2>
                <p className="bp-lead">{t.demoDesc}</p>
              </div>

              <div className="bp-replay-box">
                <pre
                  id="replay"
                  className="bp-replay-pre"
                  aria-live="polite"
                >
                  {REPLAY_LINES.slice(0, replayIndex).join("\n")}
                </pre>
                <div className="bp-replay-bar">
                  <GooeyButton
                    id="replayBtn"
                    label={t.play}
                    onClick={handlePlay}
                  />
                  <button
                    type="button"
                    id="pauseBtn"
                    className="bp-btn"
                    onClick={handlePause}
                  >
                    {t.pause}
                  </button>
                  <button
                    type="button"
                    id="resetBtn"
                    className="bp-btn"
                    onClick={handleReset}
                  >
                    {t.reset}
                  </button>
                  <span id="replayHint" className="bp-replay-hint">
                    {replayHintText}
                  </span>
                </div>
              </div>
            </div>
          </section>

          {/* 05 Roadmap */}
          <section className="bp-section" id="roadmap">
            <div className="bp-container">
              <div className="bp-section-head">
                <h2 className="bp-h2">{t.roadmapTitle}</h2>
                <p className="bp-lead">{t.roadmapDesc}</p>
              </div>

              <div className="bp-register">
                {t.roadmap.map((row) => (
                  <div key={row.phase} className="bp-register-row">
                    <span className="bp-num">{row.phase}</span>
                    <div className="bp-register-body">
                      <h3 className="bp-h3">{row.title}</h3>
                      <p className="bp-body">{row.desc}</p>
                    </div>
                    <span className="bp-meta bp-register-status">
                      {row.status}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          </section>

          {/* 06 Technology Stack */}
          <section className="bp-section bp-section-band">
            <div className="bp-container">
              <div className="bp-section-head">
                <h2 className="bp-h2">{t.stackTitle}</h2>
              </div>
              <div className="bp-stack-grid">
                {t.stack.map((item) => (
                  <div key={item.name} className="bp-stack-cell">
                    <div className="bp-h3">{item.name}</div>
                    <div className="bp-meta">{item.role}</div>
                  </div>
                ))}
              </div>
            </div>
          </section>

          {/* 06.5 Interactive Isometric Hairline Mini-Game */}
          <section className="bp-section" id="playground">
            <div className="bp-container">
              <div className="bp-section-head">
                <h2 className="bp-h2">
                  {lang === "zh" ? "DataBus 路由演练" : "DataBus packet router"}
                </h2>
                <p className="bp-lead">
                  {lang === "zh"
                    ? "移动鼠标或按 ↑ / ↓ 操控 Rust 闸门：接住实心 Fabric 合法数据包同步到 NeoForge，避开虚线交叉的未授权伪造包。"
                    : "Move pointer or press Up/Down to slide the Rust gate: catch solid Fabric packets to sync into NeoForge, and dodge dashed rogue packets."}
                </p>
              </div>
              <DataBusGame lang={lang} isWhiteprint={isWhiteprint} />
            </div>
          </section>

          {/* 07 Quick Start */}
          <section className="bp-section" id="start">
            <div className="bp-container">
              <div className="bp-section-head">
                <h2 className="bp-h2">{t.startTitle}</h2>
                <p className="bp-lead">{t.startDesc}</p>
              </div>
              <div className="bp-cmd-list">
                {COMMANDS.map((cmd) => (
                  <div key={cmd} className="bp-cmd-row">
                    <code className="bp-code">{cmd}</code>
                    <button
                      type="button"
                      className="bp-btn copy-btn"
                      onClick={() => handleCopy(cmd)}
                    >
                      {t.copy}
                    </button>
                  </div>
                ))}
              </div>
            </div>
          </section>
        </main>

        <footer className="bp-footer">
          <div className="bp-container bp-footer-grid">
            <a className="bp-brand" href="#top">
              JVM Mod Combiner
            </a>
            <p className="bp-meta">{t.footerText}</p>
            <a
              className="bp-link-inline"
              href={GITHUB_URL}
              target="_blank"
              rel="noopener noreferrer"
            >
              {t.viewSource}
            </a>
            <a className="bp-link-inline" href="#top">
              {t.backTop}
            </a>
          </div>
        </footer>

        <div
          id="toast"
          className={`bp-toast${toastMsg ? " is-open" : ""}`}
          role="status"
          aria-live="polite"
        >
          {toastMsg}
        </div>
      </div>
    </Theme>
  );
}
