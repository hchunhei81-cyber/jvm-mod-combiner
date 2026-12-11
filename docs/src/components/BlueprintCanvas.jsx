import { useEffect, useRef } from "react";
import * as THREE from "three";

/**
 * Framed Isometric Cyanotype 3D WebGL Elevation.
 * Renders the Dual-JVM Interoperability Bridge (Fabric -> Rust DataBus -> NeoForge)
 * as crisp drafting linework inside a bounded figure (zero text overlap).
 */
export function BlueprintCanvas({
  activeNode = "rust",
  replayPlaying = false,
  isWhiteprint = false,
  caption = "Fig 01 · Dual-JVM Elevation",
  scaleLabel = "SCALE 1:1 · 2 JVM",
}) {
  const canvasRef = useRef(null);
  const stateRef = useRef({ activeNode, replayPlaying, isWhiteprint });

  useEffect(() => {
    stateRef.current = { activeNode, replayPlaying, isWhiteprint };
  }, [activeNode, replayPlaying, isWhiteprint]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;

    const reducedMotion = window.matchMedia(
      "(prefers-reduced-motion: reduce)",
    ).matches;

    let renderer;
    try {
      renderer = new THREE.WebGLRenderer({
        canvas,
        antialias: true,
        alpha: true,
        powerPreference: "high-performance",
      });
    } catch {
      return;
    }

    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    renderer.setPixelRatio(dpr);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(36, 1, 0.1, 50);
    camera.position.set(0, 2.3, 7.2);
    camera.lookAt(0, 0, 0);

    const root = new THREE.Group();
    scene.add(root);

    const lineMat = new THREE.LineBasicMaterial({
      color: 0xf4f8ff,
      transparent: true,
      opacity: 0.92,
    });
    const mutedLineMat = new THREE.LineBasicMaterial({
      color: 0xf4f8ff,
      transparent: true,
      opacity: 0.36,
    });

    // Left Elevation: Fabric JVM Sandbox
    const fabricGroup = new THREE.Group();
    fabricGroup.position.set(-2.15, 0, 0);
    const fabricOuter = new THREE.LineSegments(
      new THREE.EdgesGeometry(new THREE.BoxGeometry(1.45, 1.45, 1.45)),
      lineMat,
    );
    const fabricInner = new THREE.LineSegments(
      new THREE.EdgesGeometry(new THREE.OctahedronGeometry(0.58, 0)),
      mutedLineMat,
    );
    fabricGroup.add(fabricOuter, fabricInner);
    root.add(fabricGroup);

    // Center Elevation: Rust Kernel & TCP DataBus Bridge
    const busGroup = new THREE.Group();
    const busFrame = new THREE.LineSegments(
      new THREE.EdgesGeometry(new THREE.CylinderGeometry(0.68, 0.68, 1.75, 8, 1)),
      lineMat,
    );
    busFrame.rotation.z = Math.PI * 0.5;
    busGroup.add(busFrame);

    // Bridge rails connecting Fabric -> DataBus -> NeoForge
    const railPts = [
      new THREE.Vector3(-1.42, 0.28, 0),
      new THREE.Vector3(1.42, 0.28, 0),
      new THREE.Vector3(-1.42, -0.28, 0),
      new THREE.Vector3(1.42, -0.28, 0),
    ];
    const rails = new THREE.LineSegments(
      new THREE.BufferGeometry().setFromPoints(railPts),
      mutedLineMat,
    );
    busGroup.add(rails);
    root.add(busGroup);

    // Right Elevation: NeoForge JVM Mirror
    const neoforgeGroup = new THREE.Group();
    neoforgeGroup.position.set(2.15, 0, 0);
    const neoforgeOuter = new THREE.LineSegments(
      new THREE.EdgesGeometry(new THREE.BoxGeometry(1.45, 1.45, 1.45)),
      lineMat,
    );
    const neoforgeInner = new THREE.LineSegments(
      new THREE.EdgesGeometry(new THREE.BoxGeometry(0.84, 0.84, 0.84)),
      mutedLineMat,
    );
    neoforgeGroup.add(neoforgeOuter, neoforgeInner);
    root.add(neoforgeGroup);

    // Unidirectional packet ticks traveling Fabric -> NeoForge
    const tickCount = 12;
    const tickGeo = new THREE.BoxGeometry(0.09, 0.09, 0.09);
    const tickMat = new THREE.MeshBasicMaterial({ color: 0xf4f8ff });
    const ticks = new THREE.InstancedMesh(tickGeo, tickMat, tickCount);
    root.add(ticks);

    const resize = () => {
      const rect = canvas.getBoundingClientRect();
      const w = Math.max(rect.width, 1);
      const h = Math.max(rect.height, 1);
      camera.aspect = w / h;
      camera.updateProjectionMatrix();
      renderer.setSize(w, h, false);
    };
    resize();

    const ro = new ResizeObserver(resize);
    ro.observe(canvas);

    const dummy = new THREE.Object3D();
    const clock = new THREE.Clock();
    let rafId = null;

    const renderFrame = () => {
      const t = clock.getElapsedTime();
      const {
        activeNode: node,
        replayPlaying: playing,
        isWhiteprint: whiteprint,
      } = stateRef.current;

      const inkHex = whiteprint ? 0x1e4d8c : 0xf4f8ff;
      lineMat.color.setHex(inkHex);
      mutedLineMat.color.setHex(inkHex);
      tickMat.color.setHex(inkHex);

      // Gentle architectural rotation
      const speed = playing ? 0.55 : 0.22;
      fabricInner.rotation.y = t * speed * 1.4;
      neoforgeInner.rotation.y = -t * speed * 1.2;
      busFrame.rotation.x = t * speed;

      // Subtle emphasis on selected architecture node
      fabricGroup.scale.setScalar(node === "game" || node === "agent" ? 1.07 : 1.0);
      busGroup.scale.setScalar(node === "rust" || node === "bus" ? 1.08 : 1.0);
      neoforgeGroup.scale.setScalar(node === "game" ? 1.07 : 1.0);

      root.rotation.y = Math.sin(t * 0.25) * 0.16;

      // Animate packet ticks strictly left -> right (Fabric -> NeoForge)
      const flowSpeed = playing ? 0.65 : 0.28;
      for (let i = 0; i < tickCount; i++) {
        const phase = (i / tickCount + t * flowSpeed) % 1;
        const x = -1.45 + phase * 2.9;
        const y = Math.sin(phase * Math.PI * 2 + i) * 0.12;
        dummy.position.set(x, y, 0);
        dummy.rotation.set(0, t * 1.2, 0);
        dummy.updateMatrix();
        ticks.setMatrixAt(i, dummy.matrix);
      }
      ticks.instanceMatrix.needsUpdate = true;

      renderer.render(scene, camera);
    };

    if (reducedMotion) {
      renderFrame();
    } else {
      const loop = () => {
        if (!document.hidden) renderFrame();
        rafId = requestAnimationFrame(loop);
      };
      rafId = requestAnimationFrame(loop);
    }

    return () => {
      if (rafId) cancelAnimationFrame(rafId);
      ro.disconnect();
      scene.traverse((obj) => {
        if (obj.geometry) obj.geometry.dispose();
        if (obj.material) obj.material.dispose();
      });
      renderer.dispose();
    };
  }, []);

  return (
    <figure className="bp-fig" aria-label={caption}>
      <canvas ref={canvasRef} className="bp-fig-canvas" aria-hidden="true" />
      <figcaption className="bp-fig-caption">
        <span>{caption}</span>
        <span className="bp-num">{scaleLabel}</span>
      </figcaption>
    </figure>
  );
}
