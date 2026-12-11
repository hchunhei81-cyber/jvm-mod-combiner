import * as THREE from "three";
import { PALETTE } from "./palette.js";

/**
 * High-craft organic noise-displaced obsidian-teal GLSL shader.
 * Deep #002220 glossy core with smooth Fresnel rim lighting in
 * Vivid Teal (#00B2A9) and Amber Gold (#F29F00) highlights.
 */
export function createSculptureMaterial() {
  return new THREE.ShaderMaterial({
    uniforms: {
      uTime: { value: 0 },
      uMorph: { value: 0 },
      uFocusGold: { value: 0 },
      uCoreColor: { value: new THREE.Color(0x002220) },
      uTealRim: { value: new THREE.Color(PALETTE.vividTealHex) },
      uGoldRim: { value: new THREE.Color(PALETTE.amberGoldHex) },
    },
    vertexShader: /* glsl */ `
      uniform float uTime;
      uniform float uMorph;
      varying vec3 vNormalWorld;
      varying vec3 vViewDir;
      varying float vNoise;

      // Smooth 3D trigonometric wave field for organic surface displacement
      float organicNoise(vec3 p) {
        return sin(p.x * 2.4 + uTime * 0.7) * cos(p.y * 2.2 - uTime * 0.55) * sin(p.z * 2.6 + uTime * 0.6)
             + 0.5 * sin(p.x * 4.8 - uTime * 1.1) * cos(p.z * 4.5 + uTime * 0.9);
      }

      void main() {
        float n = organicNoise(position);
        vNoise = n;
        float amp = 0.055 + uMorph * 0.065;
        vec3 displaced = position + normal * (n * amp);
        vec4 worldPos = modelMatrix * vec4(displaced, 1.0);
        vNormalWorld = normalize(mat3(modelMatrix) * normal);
        vViewDir = normalize(cameraPosition - worldPos.xyz);
        gl_Position = projectionMatrix * viewMatrix * worldPos;
      }
    `,
    fragmentShader: /* glsl */ `
      uniform vec3 uCoreColor;
      uniform vec3 uTealRim;
      uniform vec3 uGoldRim;
      uniform float uFocusGold;
      varying vec3 vNormalWorld;
      varying vec3 vViewDir;
      varying float vNoise;

      void main() {
        vec3 N = normalize(vNormalWorld);
        vec3 V = normalize(vViewDir);
        float ndotv = max(dot(N, V), 0.0);

        // Smooth Fresnel rim
        float fresnel = pow(1.0 - ndotv, 2.6);
        // Specular sheen from upper-right key light
        vec3 L = normalize(vec3(0.55, 0.75, 0.65));
        vec3 H = normalize(L + V);
        float spec = pow(max(dot(N, H), 0.0), 42.0);

        vec3 color = uCoreColor;
        color = mix(color, uTealRim, smoothstep(0.15, 0.85, fresnel) * 0.85);

        // Subtle Amber Gold rim highlight on peaks & focus
        float goldMask = smoothstep(0.55, 0.98, fresnel) * (0.45 + 0.55 * smoothstep(-0.3, 0.7, vNoise) + uFocusGold * 0.45);
        color += uGoldRim * goldMask * 0.95;
        color += vec3(1.0) * spec * 0.22;

        gl_FragColor = vec4(color, 1.0);
      }
    `,
  });
}

/**
 * High-segment architectural particle ribbon field orbiting the sculpture.
 */
export function createRibbonParticleMaterial() {
  return new THREE.ShaderMaterial({
    uniforms: {
      uTime: { value: 0 },
      uFlowSpeed: { value: 1.0 },
      uPixelRatio: { value: 1.0 },
      uMintColor: { value: new THREE.Color(PALETTE.softMintHex) },
      uGoldColor: { value: new THREE.Color(PALETTE.amberGoldHex) },
    },
    vertexShader: /* glsl */ `
      attribute float aAngle;
      attribute float aRadius;
      attribute float aBand;
      uniform float uTime;
      uniform float uFlowSpeed;
      uniform float uPixelRatio;
      varying float vGold;

      void main() {
        float t = aAngle + uTime * 0.18 * uFlowSpeed;
        float r = aRadius + 0.14 * sin(t * 3.0 + aBand * 6.2831);
        vec3 pos = vec3(
          cos(t) * r,
          sin(t * 2.0 + aBand * 3.14159) * 0.65,
          sin(t) * r
        );
        vGold = smoothstep(0.65, 1.0, sin(t * 2.0 + aBand * 6.2831));
        vec4 mvPosition = modelViewMatrix * vec4(pos, 1.0);
        gl_Position = projectionMatrix * mvPosition;
        gl_PointSize = (11.0 * uPixelRatio) / max(-mvPosition.z, 1.0);
      }
    `,
    fragmentShader: /* glsl */ `
      uniform vec3 uMintColor;
      uniform vec3 uGoldColor;
      varying float vGold;

      void main() {
        vec2 uv = gl_PointCoord * 2.0 - 1.0;
        float d = length(uv);
        if (d > 1.0) discard;
        float alpha = smoothstep(1.0, 0.2, d) * 0.72;
        vec3 col = mix(uMintColor, uGoldColor * 1.35, vGold);
        gl_FragColor = vec4(col, alpha);
      }
    `,
    transparent: true,
    depthWrite: false,
    blending: THREE.AdditiveBlending,
  });
}
