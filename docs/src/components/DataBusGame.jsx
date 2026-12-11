import { useEffect, useRef, useState } from "react";

const LANES = 3;
const LANE_Y = [92, 168, 244];
const GATE_X = 360;
const SPAWN_X = 96;
const TARGET_X = 624;

function drawIsoCube(ctx, cx, cy, r, { dashed = false, filled = false, color, bg }) {
  ctx.save();
  ctx.strokeStyle = color;
  ctx.lineWidth = 1.4;
  ctx.setLineDash(dashed ? [4, 3] : []);

  const top = [cx, cy - r];
  const right = [cx + r * 0.9, cy - r * 0.45];
  const bottom = [cx, cy + r * 0.1];
  const left = [cx - r * 0.9, cy - r * 0.45];
  const lowRight = [cx + r * 0.9, cy + r * 0.55];
  const lowBottom = [cx, cy + r * 1.1];
  const lowLeft = [cx - r * 0.9, cy + r * 0.55];

  if (filled) {
    ctx.fillStyle = bg;
    ctx.beginPath();
    ctx.moveTo(...top);
    ctx.lineTo(...right);
    ctx.lineTo(...lowRight);
    ctx.lineTo(...lowBottom);
    ctx.lineTo(...lowLeft);
    ctx.lineTo(...left);
    ctx.closePath();
    ctx.fill();
  }

  // Outer silhouette
  ctx.beginPath();
  ctx.moveTo(...top);
  ctx.lineTo(...right);
  ctx.lineTo(...lowRight);
  ctx.lineTo(...lowBottom);
  ctx.lineTo(...lowLeft);
  ctx.lineTo(...left);
  ctx.closePath();
  ctx.stroke();

  // Inner isometric ribs
  ctx.beginPath();
  ctx.moveTo(...left);
  ctx.lineTo(...bottom);
  ctx.lineTo(...right);
  ctx.moveTo(...bottom);
  ctx.lineTo(...lowBottom);
  ctx.stroke();

  if (dashed) {
    // Rogue cross mark
    ctx.setLineDash([]);
    ctx.beginPath();
    ctx.moveTo(cx - r * 0.45, cy - r * 0.45);
    ctx.lineTo(cx + r * 0.45, cy + r * 0.45);
    ctx.moveTo(cx + r * 0.45, cy - r * 0.45);
    ctx.lineTo(cx - r * 0.45, cy + r * 0.45);
    ctx.stroke();
  }
  ctx.restore();
}

export function DataBusGame({ lang = "zh", isWhiteprint = false }) {
  const canvasRef = useRef(null);
  const [running, setRunning] = useState(false);
  const [gameOver, setGameOver] = useState(false);
  const [stats, setStats] = useState({
    score: 0,
    combo: 0,
    lives: 3,
    best: Number(localStorage.getItem("jmc-bus-game-best") || 0),
    eventText: "",
  });

  const gameRef = useRef({
    lane: 1,
    gateY: LANE_Y[1],
    packets: [],
    spawnTimer: 0,
    score: 0,
    combo: 0,
    lives: 3,
    best: Number(localStorage.getItem("jmc-bus-game-best") || 0),
    running: false,
    gameOver: false,
    pulse: 0,
    whiteprint: isWhiteprint,
  });

  useEffect(() => {
    gameRef.current.whiteprint = isWhiteprint;
  }, [isWhiteprint]);

  const t =
    lang === "zh"
      ? {
          title: "DataBus 路由演练",
          desc: "移动鼠标或按 ↑ / ↓ 操控 Rust 闸门：接住实心 Fabric 合法数据包同步到 NeoForge，避开虚线交叉的未授权伪造包。",
          start: "开始演练",
          restart: "重新开始",
          pause: "暂停",
          resume: "继续",
          score: "得分",
          combo: "连击",
          lives: "完整性",
          best: "最高分",
          idleHint: "点击「开始演练」，移动鼠标或轻触通道控制闸门",
          overHint: "连接中断 · 伪造包穿透或合法包丢失",
          synced: "+10 已同步",
          blocked: "+15 已拦截伪造包",
          missed: "数据包丢失",
          breach: "state_authority_violation",
        }
      : {
          title: "DataBus packet router",
          desc: "Move pointer or press Up/Down to slide the Rust gate: catch solid Fabric packets to sync into NeoForge, and dodge dashed rogue packets.",
          start: "Start run",
          restart: "Restart",
          pause: "Pause",
          resume: "Resume",
          score: "Score",
          combo: "Combo",
          lives: "Integrity",
          best: "Best",
          idleHint: "Press Start run, then move pointer or tap lanes to steer the gate",
          overHint: "Link dropped: rogue breach or missed packet",
          synced: "+10 synced",
          blocked: "+15 rogue blocked",
          missed: "Packet missed",
          breach: "state_authority_violation",
        };

  const resetGame = (autoStart = true) => {
    const g = gameRef.current;
    g.lane = 1;
    g.gateY = LANE_Y[1];
    g.packets = [];
    g.spawnTimer = 0.4;
    g.score = 0;
    g.combo = 0;
    g.lives = 3;
    g.gameOver = false;
    g.running = autoStart;
    setGameOver(false);
    setRunning(autoStart);
    setStats((prev) => ({
      ...prev,
      score: 0,
      combo: 0,
      lives: 3,
      eventText: "",
    }));
  };

  useEffect(() => {
    const onKeyDown = (e) => {
      const g = gameRef.current;
      if (!g.running) return;
      if (e.key === "ArrowUp" || e.key === "w" || e.key === "W") {
        e.preventDefault();
        g.lane = Math.max(0, g.lane - 1);
      } else if (e.key === "ArrowDown" || e.key === "s" || e.key === "S") {
        e.preventDefault();
        g.lane = Math.min(LANES - 1, g.lane + 1);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const W = 720;
    const H = 336;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = W * dpr;
    canvas.height = H * dpr;
    ctx.scale(dpr, dpr);

    let last = performance.now();
    let rafId = null;

    const commitStats = (eventText = "") => {
      const g = gameRef.current;
      if (g.score > g.best) {
        g.best = g.score;
        localStorage.setItem("jmc-bus-game-best", String(g.best));
      }
      setStats({
        score: g.score,
        combo: g.combo,
        lives: g.lives,
        best: g.best,
        eventText,
      });
    };

    const tick = (now) => {
      const dt = Math.min((now - last) / 1000, 0.05);
      last = now;
      const g = gameRef.current;

      // Smooth gate follow
      const targetY = LANE_Y[g.lane];
      g.gateY += (targetY - g.gateY) * Math.min(1, dt * 16);
      g.pulse = Math.max(0, g.pulse - dt * 3);

      if (g.running && !g.gameOver) {
        g.spawnTimer -= dt;
        const speed = 155 + Math.min(g.score * 0.45, 160);
        if (g.spawnTimer <= 0) {
          const lane = Math.floor(Math.random() * LANES);
          const isRogue = Math.random() < 0.34;
          g.packets.push({
            x: SPAWN_X + 26,
            lane,
            y: LANE_Y[lane],
            isRogue,
            resolved: false,
            passed: false,
          });
          g.spawnTimer = Math.max(0.58, 1.25 - g.score * 0.002);
        }

        for (const p of g.packets) {
          p.x += speed * dt;
          if (!p.resolved && p.x >= GATE_X - 18 && p.x <= GATE_X + 18) {
            const aligned = Math.abs(g.gateY - p.y) < 26;
            if (aligned) {
              p.resolved = true;
              if (p.isRogue) {
                g.lives -= 1;
                g.combo = 0;
                g.pulse = 1;
                commitStats(t.breach);
              } else {
                g.combo += 1;
                g.score += 10 + Math.min(g.combo * 2, 20);
                g.pulse = 0.7;
                p.passed = true;
                commitStats(t.synced);
              }
            }
          } else if (!p.resolved && p.x > GATE_X + 22) {
            p.resolved = true;
            if (p.isRogue) {
              g.score += 15;
              commitStats(t.blocked);
            } else {
              g.lives -= 1;
              g.combo = 0;
              commitStats(t.missed);
            }
          }
        }

        g.packets = g.packets.filter(
          (p) => p.x < TARGET_X - 18 && !(p.resolved && !p.passed),
        );

        if (g.lives <= 0) {
          g.lives = 0;
          g.running = false;
          g.gameOver = true;
          setRunning(false);
          setGameOver(true);
          commitStats(t.overHint);
        }
      }

      // Draw Isometric Blueprint Scene
      const ink = g.whiteprint ? "#1c4a82" : "#f4f8ff";
      const muted = g.whiteprint ? "rgba(28,74,130,0.32)" : "rgba(244,248,255,0.28)";
      const fillBg = g.whiteprint ? "#eef3fa" : "#10315c";

      ctx.clearRect(0, 0, W, H);

      // Draw 3 hairline lanes
      ctx.strokeStyle = muted;
      ctx.lineWidth = 1;
      for (let i = 0; i < LANES; i++) {
        const y = LANE_Y[i];
        ctx.beginPath();
        ctx.moveTo(SPAWN_X + 24, y);
        ctx.lineTo(TARGET_X - 24, y);
        ctx.stroke();

        ctx.fillStyle = muted;
        ctx.font = '500 11px "IBM Plex Mono", monospace';
        ctx.fillText(`0${i + 1}`, SPAWN_X + 34, y - 8);
      }

      // Vertical DataBus gate guide line
      ctx.strokeStyle = muted;
      ctx.setLineDash([4, 4]);
      ctx.beginPath();
      ctx.moveTo(GATE_X, 36);
      ctx.lineTo(GATE_X, H - 36);
      ctx.stroke();
      ctx.setLineDash([]);

      // Left Fabric JVM & Right NeoForge JVM isometric towers
      drawIsoCube(ctx, SPAWN_X - 16, 168, 28, { color: ink, filled: true, bg: fillBg });
      drawIsoCube(ctx, TARGET_X + 16, 168, 28, { color: ink, filled: true, bg: fillBg });

      ctx.fillStyle = ink;
      ctx.font = '500 11px "IBM Plex Mono", monospace';
      ctx.textAlign = "center";
      ctx.fillText("FABRIC", SPAWN_X - 16, 224);
      ctx.fillText("NEOFORGE", TARGET_X + 16, 224);
      ctx.fillText("RUST GATE", GATE_X, 26);
      ctx.textAlign = "left";

      // Rust DataBus Gate (isometric frame)
      const gateR = 20 + g.pulse * 4;
      drawIsoCube(ctx, GATE_X, g.gateY, gateR, {
        color: ink,
        filled: true,
        bg: fillBg,
      });

      // Packets
      for (const p of g.packets) {
        drawIsoCube(ctx, p.x, p.y, 12, {
          dashed: p.isRogue,
          filled: !p.isRogue,
          color: ink,
          bg: fillBg,
        });
      }

      rafId = requestAnimationFrame(tick);
    };

    rafId = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(rafId);
  }, [lang, t.blocked, t.breach, t.missed, t.overHint, t.synced]);

  const steerFromClientY = (clientY) => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    const rel = (clientY - rect.top) / Math.max(rect.height, 1);
    const lane = rel < 0.36 ? 0 : rel < 0.66 ? 1 : 2;
    gameRef.current.lane = lane;
  };

  return (
    <div className="bp-game-wrap">
      <div className="bp-game-hud">
        <div>
          <span className="bp-meta">{t.score}</span>
          <strong className="bp-num">{stats.score}</strong>
        </div>
        <div>
          <span className="bp-meta">{t.combo}</span>
          <strong className="bp-num">x{stats.combo}</strong>
        </div>
        <div>
          <span className="bp-meta">{t.lives}</span>
          <strong className="bp-num">{"■ ".repeat(stats.lives).trim() || "0"}</strong>
        </div>
        <div>
          <span className="bp-meta">{t.best}</span>
          <strong className="bp-num">{stats.best}</strong>
        </div>
      </div>

      <div
        className="bp-fig bp-game-stage"
        onPointerMove={(e) => steerFromClientY(e.clientY)}
        onPointerDown={(e) => {
          steerFromClientY(e.clientY);
          if (!gameRef.current.running && !gameRef.current.gameOver) {
            resetGame(true);
          }
        }}
      >
        <canvas
          ref={canvasRef}
          className="bp-game-canvas"
          aria-label={t.title}
        />
        <div className="bp-fig-caption">
          <span>{stats.eventText || (gameOver ? t.overHint : t.idleHint)}</span>
          <span className="bp-num">3 LANES · HAIRLINE ISO</span>
        </div>
      </div>

      <div className="bp-replay-bar">
        {!running && !gameOver && (
          <button
            type="button"
            className="bp-btn bp-btn-primary"
            onClick={() => resetGame(true)}
          >
            {t.start}
          </button>
        )}
        {running && (
          <button
            type="button"
            className="bp-btn"
            onClick={() => {
              gameRef.current.running = false;
              setRunning(false);
            }}
          >
            {t.pause}
          </button>
        )}
        {!running && !gameOver && stats.score > 0 && (
          <button
            type="button"
            className="bp-btn"
            onClick={() => {
              gameRef.current.running = true;
              setRunning(true);
            }}
          >
            {t.resume}
          </button>
        )}
        <button
          type="button"
          className="bp-btn"
          onClick={() => resetGame(true)}
        >
          {t.restart}
        </button>
      </div>
    </div>
  );
}
