// T24 fork — builds a blurred, wallpaper-sampled Windows 11 Mica texture for
// #island once per wallpaper change so the notch matches the taskbar with zero
// per-frame blur cost and buttery spring animations.

import "./mica.css";
import { invoke } from "@tauri-apps/api/core";
import { IS_TAURI } from "../core/bridge";

interface MicaWallpaper {
  signature: string;
  dataUrl: string;
}

const TEX_W = 256;
const TEX_H = 144;
const BLEED = 24;
const CHECK_MS = 30_000;

let lastSig: string | null = null;
let timer: number | null = null;
let busy = false;

function setScreenSize(screen?: { width: number; height: number }) {
  const w = Math.max(1, Math.round(screen?.width || window.screen.width || 1920));
  const h = Math.max(1, Math.round(screen?.height || window.screen.height || 1080));
  const root = document.documentElement.style;
  root.setProperty("--t24-mica-w", `${w}px`);
  root.setProperty("--t24-mica-h", `${h}px`);
}

function loadImage(src: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error("wallpaper decode failed"));
    img.src = src;
  });
}

function buildMicaTexture(img: HTMLImageElement, targetW: number, targetH: number): string {
  const canvas = document.createElement("canvas");
  canvas.width = TEX_W;
  canvas.height = TEX_H;
  const ctx = canvas.getContext("2d");
  if (!ctx) return "";

  const srcW = img.naturalWidth || targetW;
  const srcH = img.naturalHeight || targetH;
  const outW = TEX_W + BLEED * 2;
  const outH = TEX_H + BLEED * 2;

  // Match Windows' "Fill" (cover) projection, padded past the edges so the
  // Gaussian blur kernel never pulls dark/transparent pixels into the top bar.
  const srcRatio = srcW / srcH;
  const dstRatio = outW / outH;
  let drawW = outW;
  let drawH = outH;
  if (srcRatio > dstRatio) {
    drawH = outH;
    drawW = outH * srcRatio;
  } else {
    drawW = outW;
    drawH = outW / srcRatio;
  }
  const dx = (TEX_W - drawW) / 2;
  const dy = (TEX_H - drawH) / 2;

  ctx.filter = "blur(16px) saturate(1.55) brightness(0.76)";
  ctx.drawImage(img, dx, dy, drawW, drawH);
  ctx.filter = "none";

  // Ultra-subtle monochrome grain to prevent 8-bit banding on dark gradients,
  // matching Windows 11's native Mica/Acrylic surface texture.
  try {
    const frame = ctx.getImageData(0, 0, TEX_W, TEX_H);
    const d = frame.data;
    let seed = 0x9e3779b9;
    for (let i = 0; i < d.length; i += 4) {
      seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
      const n = ((seed >>> 24) - 128) * 0.03;
      d[i] = Math.max(0, Math.min(255, d[i] + n));
      d[i + 1] = Math.max(0, Math.min(255, d[i + 1] + n));
      d[i + 2] = Math.max(0, Math.min(255, d[i + 2] + n));
    }
    ctx.putImageData(frame, 0, 0);
  } catch {
    // Ignore if canvas pixel access is unavailable.
  }

  return canvas.toDataURL("image/png");
}

export async function refreshMica(screen?: { width: number; height: number }): Promise<void> {
  setScreenSize(screen);
  if (!IS_TAURI || busy) return;
  busy = true;
  try {
    const res = await invoke<MicaWallpaper | null>("t24_mica_wallpaper", {
      prevSig: lastSig,
    });
    if (!res) return;
    const img = await loadImage(res.dataUrl);
    const w = Math.max(1, Math.round(screen?.width || window.screen.width || 1920));
    const h = Math.max(1, Math.round(screen?.height || window.screen.height || 1080));
    const tex = buildMicaTexture(img, w, h);
    if (tex) {
      document.documentElement.style.setProperty("--t24-mica-image", `url("${tex}")`);
      lastSig = res.signature;
    }
  } catch {
    // Keep the CSS Mica fallback tint if wallpaper reading fails.
  } finally {
    busy = false;
  }
}

export function initMica(screen?: { width: number; height: number }): void {
  void refreshMica(screen);
  if (!IS_TAURI || timer != null) return;
  timer = window.setInterval(() => void refreshMica(), CHECK_MS);
}
