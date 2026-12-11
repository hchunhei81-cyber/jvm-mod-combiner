import { SceneManager } from "./scene.js";
import { ScrollChoreographer } from "./scroll.js";

function hasWebGLSupport() {
  try {
    const testCanvas = document.createElement("canvas");
    return Boolean(
      window.WebGLRenderingContext &&
        (testCanvas.getContext("webgl2") || testCanvas.getContext("webgl")),
    );
  } catch {
    return false;
  }
}

document.addEventListener("DOMContentLoaded", () => {
  const canvas = document.getElementById("webgl-canvas");
  const isSubpage = Boolean(document.body.dataset.page);
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  let sceneManager = null;

  if (canvas && hasWebGLSupport()) {
    try {
      sceneManager = new SceneManager(canvas, {
        ambientOnly: isSubpage,
        reducedMotion,
      });
      document.body.classList.add("has-webgl");
    } catch (err) {
      console.warn("[WebGL] Initialization failed, falling back to CSS canvas:", err);
      canvas.hidden = true;
    }
  } else if (canvas) {
    canvas.hidden = true;
  }

  const scrollChoreographer = new ScrollChoreographer(sceneManager, {
    ambientOnly: isSubpage,
    reducedMotion,
  });

  // Bridge custom events from main.js / pages.js into the 3D scene
  window.addEventListener("jmc:arch-node", (e) => {
    if (sceneManager && e.detail?.node) {
      sceneManager.setFocusedNode(e.detail.node);
    }
  });

  window.addEventListener("jmc:replay-state", (e) => {
    if (sceneManager) {
      sceneManager.setReplayActive(e.detail?.state === "playing");
    }
  });

  window.addEventListener("jmc:theme", (e) => {
    if (sceneManager) {
      sceneManager.setTheme(Boolean(e.detail?.light));
    }
  });

  // Clean WebGL & Lenis disposal on page unload
  window.addEventListener("pagehide", () => {
    scrollChoreographer.dispose();
    if (sceneManager) {
      sceneManager.dispose();
      sceneManager = null;
    }
  });
});
