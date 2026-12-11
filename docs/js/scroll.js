import gsap from "gsap";
import { ScrollTrigger } from "gsap/ScrollTrigger";
import Lenis from "lenis";

gsap.registerPlugin(ScrollTrigger);

/**
 * 9-section camera & morph choreography for index.html.
 * Each keyframe maps a DOM section to exact camera coordinates, lookAt, and 3D morph state.
 */
const SECTION_KEYFRAMES = [
  {
    selector: "section.hero",
    camX: 0.0,
    camY: 0.2,
    camZ: 8.6,
    lookX: 0.0,
    lookY: 0.0,
    lookZ: 0.0,
    separation: 0,
    morphAmount: 0.0,
    flowSpeed: 1.0,
    ringTilt: 0.0,
    busScale: 1.0,
  },
  {
    selector: "section.metrics",
    camX: 0.0,
    camY: 1.6,
    camZ: 8.4,
    lookX: 0.0,
    lookY: 0.0,
    lookZ: 0.0,
    separation: 0,
    morphAmount: 0.15,
    flowSpeed: 1.3,
    ringTilt: 0.12,
    busScale: 1.02,
  },
  {
    selector: "section#data-flow",
    camX: -0.6,
    camY: 0.5,
    camZ: 8.2,
    lookX: 0.0,
    lookY: 0.0,
    lookZ: 0.0,
    separation: 0,
    morphAmount: 0.25,
    flowSpeed: 2.0,
    ringTilt: -0.18,
    busScale: 1.04,
  },
  {
    selector: "section#features",
    camX: 0.6,
    camY: 0.2,
    camZ: 8.2,
    lookX: 0.0,
    lookY: 0.0,
    lookZ: 0.0,
    separation: 0,
    morphAmount: 0.45,
    flowSpeed: 1.4,
    ringTilt: 0.24,
    busScale: 1.0,
  },
  {
    selector: "section#architecture",
    camX: 0.0,
    camY: 0.1,
    camZ: 7.8,
    lookX: 0.0,
    lookY: 0.0,
    lookZ: 0.0,
    separation: 0,
    morphAmount: 0.2,
    flowSpeed: 1.6,
    ringTilt: 0.0,
    busScale: 1.05,
  },
  {
    selector: "section#demo",
    camX: -0.5,
    camY: -0.4,
    camZ: 8.2,
    lookX: 0.0,
    lookY: 0.0,
    lookZ: 0.0,
    separation: 0,
    morphAmount: 0.3,
    flowSpeed: 2.3,
    ringTilt: -0.25,
    busScale: 1.02,
  },
  {
    selector: "section#roadmap",
    camX: 0.6,
    camY: 1.0,
    camZ: 8.4,
    lookX: 0.0,
    lookY: 0.0,
    lookZ: 0.0,
    separation: 0,
    morphAmount: 0.35,
    flowSpeed: 1.2,
    ringTilt: 0.48,
    busScale: 1.0,
  },
  {
    selector: "section.stack-section",
    camX: 0.0,
    camY: 2.4,
    camZ: 8.4,
    lookX: 0.0,
    lookY: 0.0,
    lookZ: 0.0,
    separation: 0,
    morphAmount: 0.1,
    flowSpeed: 1.1,
    ringTilt: 0.0,
    busScale: 0.98,
  },
  {
    selector: "section#start",
    camX: 0.4,
    camY: 0.3,
    camZ: 8.6,
    lookX: 0.0,
    lookY: 0.0,
    lookZ: 0.0,
    separation: 0,
    morphAmount: 0.05,
    flowSpeed: 0.9,
    ringTilt: 0.1,
    busScale: 1.0,
  },
];

export class ScrollChoreographer {
  constructor(sceneManager, { ambientOnly = false, reducedMotion = false } = {}) {
    this.sceneManager = sceneManager;
    this.ambientOnly = ambientOnly;
    this.reducedMotion = reducedMotion;
    this.lenis = null;
    this.triggers = [];

    if (this.reducedMotion) {
      return;
    }

    this._initLenis();
    if (!this.ambientOnly) {
      this._initCameraChoreography();
      this._initHudReveals();
    }
  }

  _initLenis() {
    this.lenis = new Lenis({
      duration: 1.15,
      easing: (t) => Math.min(1, 1.001 - Math.pow(2, -10 * t)),
      smoothWheel: true,
      touchMultiplier: 1.4,
    });

    this.lenis.on("scroll", ScrollTrigger.update);

    this._rafCallback = (time) => {
      if (this.lenis) {
        this.lenis.raf(time * 1000);
      }
    };
    gsap.ticker.add(this._rafCallback);
    gsap.ticker.lagSmoothing(0);

    // Smooth anchor links
    document.querySelectorAll('a[href^="#"]').forEach((anchor) => {
      anchor.addEventListener("click", (e) => {
        const id = anchor.getAttribute("href");
        if (!id || id === "#") return;
        const target = document.querySelector(id);
        if (target && this.lenis) {
          e.preventDefault();
          this.lenis.scrollTo(target, { offset: -72 });
        }
      });
    });
  }

  _initCameraChoreography() {
    if (!this.sceneManager) return;
    const state = this.sceneManager.state;

    SECTION_KEYFRAMES.forEach((kf, index) => {
      if (index === 0) return;
      const el = document.querySelector(kf.selector);
      if (!el) return;

      const tween = gsap.to(state, {
        camX: kf.camX,
        camY: kf.camY,
        camZ: kf.camZ,
        lookX: kf.lookX,
        lookY: kf.lookY,
        lookZ: kf.lookZ,
        separation: kf.separation,
        morphAmount: kf.morphAmount,
        flowSpeed: kf.flowSpeed,
        ringTilt: kf.ringTilt,
        busScale: kf.busScale,
        ease: "none",
        immediateRender: false,
        scrollTrigger: {
          trigger: el,
          start: "top bottom",
          end: "center center",
          scrub: 1.5,
        },
      });

      if (tween.scrollTrigger) {
        this.triggers.push(tween.scrollTrigger);
      }
    });
  }

  _initHudReveals() {
    const groups = [
      ".flow-step",
      ".feature-card",
      ".roadmap-item",
      ".stack-grid div",
    ];
    groups.forEach((selector) => {
      const els = gsap.utils.toArray(selector);
      if (!els.length) return;
      gsap.from(els, {
        y: 22,
        opacity: 0,
        duration: 0.65,
        stagger: 0.07,
        ease: "power2.out",
        clearProps: "transform,opacity",
        scrollTrigger: {
          trigger: els[0].parentElement,
          start: "top 86%",
          once: true,
        },
      });
    });
  }

  dispose() {
    this.triggers.forEach((t) => t.kill());
    this.triggers = [];
    ScrollTrigger.getAll().forEach((t) => t.kill());

    if (this._rafCallback) {
      gsap.ticker.remove(this._rafCallback);
    }
    if (this.lenis) {
      this.lenis.destroy();
      this.lenis = null;
    }
  }
}
