import * as THREE from "three";
import { EffectComposer } from "three/addons/postprocessing/EffectComposer.js";
import { RenderPass } from "three/addons/postprocessing/RenderPass.js";
import { UnrealBloomPass } from "three/addons/postprocessing/UnrealBloomPass.js";
import { OutputPass } from "three/addons/postprocessing/OutputPass.js";
import { PALETTE } from "./palette.js";
import { createRibbonParticleMaterial } from "./shaders.js";

export class SceneManager {
  constructor(canvas, { ambientOnly = false, reducedMotion = false } = {}) {
    this.canvas = canvas;
    this.ambientOnly = ambientOnly;
    this.reducedMotion = reducedMotion;
    this.isMobile = window.innerWidth < 768;
    this.isDisposed = false;
    this.isPaused = false;
    this.rafId = null;

    this.clock = new THREE.Clock();
    this.pointer = { targetX: 0, targetY: 0, currentX: 0, currentY: 0 };
    this.finePointer = window.matchMedia("(pointer: fine)").matches;

    // Centered at x = 0 with camZ >= 8.2 so bounding width fits inside middle 36vw
    this.state = {
      camX: 0,
      camY: ambientOnly ? 0.35 : 0.2,
      camZ: ambientOnly ? 9.2 : 8.6,
      lookX: 0,
      lookY: 0,
      lookZ: 0,
      separation: 0,
      morphAmount: 0,
      flowSpeed: 1.0,
      ringTilt: 0,
      busScale: 1.0,
    };

    this.focusGold = 0;
    this.replayBoost = 0;

    this._initRenderer();
    this._initScene();
    this._initLights();
    this._initAstrolabe();
    this._initPostProcessing();
    this._bindEvents();

    if (this.reducedMotion) {
      this.renderFrame(0);
    } else {
      this._startLoop();
    }
  }

  _initRenderer() {
    this.dpr = Math.min(window.devicePixelRatio || 1, 2);
    this.renderer = new THREE.WebGLRenderer({
      canvas: this.canvas,
      antialias: !this.isMobile,
      powerPreference: "high-performance",
      alpha: false,
    });
    this.renderer.setPixelRatio(this.dpr);
    this.renderer.setSize(window.innerWidth, window.innerHeight, false);
    this.renderer.toneMapping = THREE.ACESFilmicToneMapping;
    this.renderer.toneMappingExposure = 1.05;
  }

  _initScene() {
    this.scene = new THREE.Scene();
    this.scene.background = new THREE.Color(PALETTE.deepTealHex);
    this.scene.fog = new THREE.FogExp2(PALETTE.deepTealHex, 0.038);

    this.camera = new THREE.PerspectiveCamera(
      42,
      window.innerWidth / Math.max(window.innerHeight, 1),
      0.1,
      60,
    );
    this.camera.position.set(this.state.camX, this.state.camY, this.state.camZ);
  }

  _initLights() {
    this.hemiLight = new THREE.HemisphereLight(
      PALETTE.softMintHex,
      PALETTE.deepTealHex,
      0.9,
    );
    this.scene.add(this.hemiLight);

    this.keyLight = new THREE.DirectionalLight(PALETTE.crispWhiteHex, 1.4);
    this.keyLight.position.set(4, 6, 6);
    this.scene.add(this.keyLight);

    this.rimLight = new THREE.DirectionalLight(PALETTE.amberGoldHex, 1.8);
    this.rimLight.position.set(-5, 3, -4);
    this.scene.add(this.rimLight);
  }

  _initAstrolabe() {
    this.nexusGroup = new THREE.Group();
    this.nexusGroup.position.set(0, 0, 0);
    this.scene.add(this.nexusGroup);

    // 1. Compact Amber Gold Central Core Crystal (OctahedronGeometry radius 0.6)
    const crystalGeo = new THREE.OctahedronGeometry(0.6, 0);
    this.crystalMat = new THREE.MeshPhysicalMaterial({
      color: PALETTE.amberGoldHex,
      emissive: PALETTE.amberGoldHex,
      emissiveIntensity: 0.45,
      metalness: 0.65,
      roughness: 0.18,
      clearcoat: 0.9,
      flatShading: true,
    });
    this.crystalMesh = new THREE.Mesh(crystalGeo, this.crystalMat);
    this.nexusGroup.add(this.crystalMesh);

    const crystalEdges = new THREE.LineSegments(
      new THREE.EdgesGeometry(crystalGeo),
      new THREE.LineBasicMaterial({
        color: PALETTE.crispWhiteHex,
        transparent: true,
        opacity: 0.85,
      }),
    );
    this.crystalMesh.add(crystalEdges);

    // 2. Thin Layered Gyroscopic Orbital Rings (#00B2A9, tube radius 0.02)
    this.rings = [];
    const ringConfigs = [
      { r: 1.15, color: PALETTE.vividTealHex, tiltX: 0.55, tiltY: 0.2 },
      { r: 1.45, color: PALETTE.vividTealHex, tiltX: -0.65, tiltY: 0.85 },
      { r: 1.75, color: PALETTE.vividTealHex, tiltX: 1.1, tiltY: -0.45 },
      { r: 2.05, color: PALETTE.softMintHex, tiltX: 0.18, tiltY: 0.0 },
    ];

    ringConfigs.forEach((cfg) => {
      const geo = new THREE.TorusGeometry(cfg.r, 0.02, 12, 128);
      const mat = new THREE.MeshBasicMaterial({
        color: cfg.color,
        transparent: true,
        opacity: 0.9,
      });
      const mesh = new THREE.Mesh(geo, mat);
      mesh.rotation.set(cfg.tiltX, cfg.tiltY, 0);
      this.nexusGroup.add(mesh);
      this.rings.push(mesh);
    });

    // 3. Crisp #FFFFFF Micro-Tick Marks around Outer Calibration Ring (r = 2.05)
    const tickCount = 48;
    const tickGeo = new THREE.BoxGeometry(0.015, 0.09, 0.015);
    const tickMat = new THREE.MeshBasicMaterial({
      color: PALETTE.crispWhiteHex,
    });
    this.tickMarks = new THREE.InstancedMesh(tickGeo, tickMat, tickCount);
    const dummy = new THREE.Object3D();
    for (let i = 0; i < tickCount; i++) {
      const angle = (i / tickCount) * Math.PI * 2;
      const r = 2.05;
      dummy.position.set(Math.cos(angle) * r, Math.sin(angle) * r, 0);
      dummy.rotation.set(0, 0, angle + Math.PI * 0.5);
      dummy.scale.set(1, i % 4 === 0 ? 1.6 : 0.85, 1);
      dummy.updateMatrix();
      this.tickMarks.setMatrixAt(i, dummy.matrix);
    }
    this.tickMarks.instanceMatrix.needsUpdate = true;
    this.rings[3].add(this.tickMarks);

    // 4. Compact Particle Ribbon constrained inside radius 1.25 - 1.95
    const count = this.isMobile ? 400 : 900;
    const ribbonGeo = new THREE.BufferGeometry();
    const positions = new Float32Array(count * 3);
    const angles = new Float32Array(count);
    const radii = new Float32Array(count);
    const bands = new Float32Array(count);

    for (let i = 0; i < count; i++) {
      angles[i] = (i / count) * Math.PI * 2;
      radii[i] = 1.25 + Math.random() * 0.7;
      bands[i] = Math.random();
    }

    ribbonGeo.setAttribute("position", new THREE.BufferAttribute(positions, 3));
    ribbonGeo.setAttribute("aAngle", new THREE.BufferAttribute(angles, 1));
    ribbonGeo.setAttribute("aRadius", new THREE.BufferAttribute(radii, 1));
    ribbonGeo.setAttribute("aBand", new THREE.BufferAttribute(bands, 1));

    this.ribbonMat = createRibbonParticleMaterial();
    this.ribbonMat.uniforms.uPixelRatio.value = this.dpr;
    this.ribbonPoints = new THREE.Points(ribbonGeo, this.ribbonMat);
    this.ribbonPoints.frustumCulled = false;
    this.nexusGroup.add(this.ribbonPoints);
  }

  _initPostProcessing() {
    if (this.isMobile || this.ambientOnly) {
      this.composer = null;
      return;
    }

    this.composer = new EffectComposer(this.renderer);
    this.composer.addPass(new RenderPass(this.scene, this.camera));

    this.bloomPass = new UnrealBloomPass(
      new THREE.Vector2(window.innerWidth, window.innerHeight),
      0.32,
      0.28,
      0.8,
    );
    this.composer.addPass(this.bloomPass);
    this.composer.addPass(new OutputPass());
  }

  _bindEvents() {
    this._onResize = () => {
      if (this.isDisposed) return;
      const w = window.innerWidth;
      const h = Math.max(window.innerHeight, 1);
      this.dpr = Math.min(window.devicePixelRatio || 1, 2);

      this.camera.aspect = w / h;
      this.camera.updateProjectionMatrix();

      this.renderer.setPixelRatio(this.dpr);
      this.renderer.setSize(w, h, false);

      if (this.composer) {
        this.composer.setSize(w, h);
        if (this.bloomPass) {
          this.bloomPass.setSize(w, h);
        }
      }
      if (this.ribbonMat) {
        this.ribbonMat.uniforms.uPixelRatio.value = this.dpr;
      }
    };

    this._onPointerMove = (e) => {
      if (!this.finePointer || this.isMobile) return;
      this.pointer.targetX = (e.clientX / window.innerWidth) * 2 - 1;
      this.pointer.targetY = -(e.clientY / window.innerHeight) * 2 + 1;
    };

    this._onVisibilityChange = () => {
      this.isPaused = document.hidden;
      if (!this.isPaused && !this.reducedMotion && !this.rafId) {
        this.clock.getDelta();
        this._startLoop();
      }
    };

    this._onContextLost = (e) => {
      e.preventDefault();
      this._stopLoop();
    };

    this._onContextRestored = () => {
      if (!this.reducedMotion) this._startLoop();
    };

    window.addEventListener("resize", this._onResize, { passive: true });
    window.addEventListener("pointermove", this._onPointerMove, { passive: true });
    document.addEventListener("visibilitychange", this._onVisibilityChange);
    this.canvas.addEventListener("webglcontextlost", this._onContextLost);
    this.canvas.addEventListener("webglcontextrestored", this._onContextRestored);
  }

  setFocusedNode(nodeKey) {
    this.focusGold = nodeKey === "rust" || nodeKey === "bus" ? 1.0 : 0.35;
    this.crystalMat.emissiveIntensity = 0.45 + this.focusGold * 0.45;
  }

  setReplayActive(active) {
    this.replayBoost = active ? 1.3 : 0;
  }

  setTheme(isLight) {
    const bgHex = isLight ? 0x0b5b56 : PALETTE.deepTealHex;
    this.scene.background.setHex(bgHex);
    this.scene.fog.color.setHex(bgHex);
  }

  _startLoop() {
    if (this.rafId || this.isDisposed) return;
    const tick = () => {
      if (this.isDisposed || this.isPaused) {
        this.rafId = null;
        return;
      }
      const dt = Math.min(this.clock.getDelta(), 0.05);
      this.renderFrame(dt);
      this.rafId = requestAnimationFrame(tick);
    };
    this.rafId = requestAnimationFrame(tick);
  }

  _stopLoop() {
    if (this.rafId) {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
  }

  renderFrame(dt) {
    const elapsed = this.clock.elapsedTime;

    const damp = 1 - Math.exp(-5.0 * Math.max(dt, 0.001));
    this.pointer.currentX += (this.pointer.targetX - this.pointer.currentX) * damp;
    this.pointer.currentY += (this.pointer.targetY - this.pointer.currentY) * damp;

    const parallaxX = this.finePointer && !this.isMobile ? this.pointer.currentX * 0.22 : 0;
    const parallaxY = this.finePointer && !this.isMobile ? this.pointer.currentY * 0.16 : 0;

    if (this.ambientOnly) {
      this.camera.position.set(
        Math.sin(elapsed * 0.12) * 0.35 + parallaxX,
        0.35 + Math.cos(elapsed * 0.1) * 0.15 + parallaxY,
        9.2,
      );
      this.camera.lookAt(0, 0, 0);
    } else {
      this.camera.position.set(
        this.state.camX + parallaxX,
        this.state.camY + parallaxY,
        this.state.camZ,
      );
      this.camera.lookAt(this.state.lookX, this.state.lookY, this.state.lookZ);
    }

    this.nexusGroup.scale.setScalar(this.state.busScale);
    this.nexusGroup.rotation.z = this.state.ringTilt;

    // Gyroscopic astrolabe rotations
    this.crystalMesh.rotation.y = elapsed * 0.45;
    this.crystalMesh.rotation.x = elapsed * 0.25;

    this.rings[0].rotation.z = elapsed * 0.35;
    this.rings[1].rotation.x = -0.65 + elapsed * 0.22;
    this.rings[2].rotation.y = -0.45 - elapsed * 0.28;
    this.rings[3].rotation.z = -elapsed * 0.1;

    this.ribbonPoints.rotation.y = -elapsed * 0.08;
    this.ribbonMat.uniforms.uTime.value = elapsed;
    this.ribbonMat.uniforms.uFlowSpeed.value =
      this.state.flowSpeed + this.replayBoost;

    if (this.composer) {
      this.composer.render();
    } else {
      this.renderer.render(this.scene, this.camera);
    }
  }

  dispose() {
    if (this.isDisposed) return;
    this.isDisposed = true;
    this._stopLoop();

    window.removeEventListener("resize", this._onResize);
    window.removeEventListener("pointermove", this._onPointerMove);
    document.removeEventListener("visibilitychange", this._onVisibilityChange);
    this.canvas.removeEventListener("webglcontextlost", this._onContextLost);
    this.canvas.removeEventListener("webglcontextrestored", this._onContextRestored);

    this.scene.traverse((obj) => {
      if (obj.geometry) obj.geometry.dispose();
      if (obj.material) {
        if (Array.isArray(obj.material)) {
          obj.material.forEach((m) => m.dispose());
        } else {
          obj.material.dispose();
        }
      }
    });

    if (this.composer) {
      this.composer.dispose();
    }
    this.renderer.dispose();
  }
}
