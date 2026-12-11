import * as THREE from "three";

export const PALETTE = Object.freeze({
  // 50% Primary Canvas & Fog
  deepTealHex: 0x004541,
  deepTealCss: "#004541",
  deepTealSurfaceCss: "#003835",

  // 40% Typography, Structural Borders & Core Meshes
  crispWhiteHex: 0xffffff,
  crispWhiteCss: "#FFFFFF",
  softMintHex: 0x80cfcb,
  softMintCss: "#80CFCB",
  vividTealHex: 0x00b2a9,
  vividTealCss: "#00B2A9",

  // 10% Accent Highlights, Rim Lighting, Bloom & Primary CTAs
  amberGoldHex: 0xf29f00,
  amberGoldCss: "#F29F00",
});

export function createPaletteColors() {
  return {
    deepTeal: new THREE.Color(PALETTE.deepTealHex),
    crispWhite: new THREE.Color(PALETTE.crispWhiteHex),
    softMint: new THREE.Color(PALETTE.softMintHex),
    vividTeal: new THREE.Color(PALETTE.vividTealHex),
    amberGold: new THREE.Color(PALETTE.amberGoldHex),
  };
}
