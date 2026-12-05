import React from "react";
import {
  AbsoluteFill,
  Easing,
  Img,
  interpolate,
  OffthreadVideo,
  staticFile,
  useCurrentFrame,
  useVideoConfig,
} from "remotion";
import { theme, unit } from "../theme";
import type { CameraKey, Footage, Shot } from "../types";
import { Backdrop, Rich, RiseIn, useRise } from "./Common";

type Layout = { W: number; H: number; left: number; top: number; w: number; h: number; capH: number };

/** The window sits centred under a caption band; this is the "wide shot". */
const layout = (W: number, H: number, aspect: number): Layout => {
  const square = W / H < 1.3;
  const capH = H * (square ? 0.22 : 0.25);
  const availH = H - capH - H * 0.06;
  const w = Math.min(W * (square ? 0.95 : 0.86), availH * aspect);
  const h = w / aspect;
  return { W, H, left: (W - w) / 2, top: capH, w, h, capH };
};

/** The stage point to centre on for one key, kept inside the window when zoomed in far
 *  enough that the window fills the frame, so no backdrop shows at the edges. */
const lookAt = (k: CameraKey, L: Layout): { x: number; y: number; z: number } => {
  if (k.x === undefined || k.y === undefined) return { x: L.W / 2, y: L.H / 2, z: k.z };
  const fit = (p: number, lo: number, size: number, view: number) => {
    const min = lo + view / 2;
    const max = lo + size - view / 2;
    return min <= max ? Math.min(max, Math.max(min, p)) : lo + size / 2;
  };
  return {
    x: fit(L.left + k.x * L.w, L.left, L.w, L.W / k.z),
    y: fit(L.top + k.y * L.h, L.top, L.h, L.H / k.z),
    z: k.z,
  };
};

const ease = Easing.bezier(0.65, 0, 0.25, 1);

/** Camera position at a frame: eased moves between keys, holding before the first and after the last. */
const camera = (keys: CameraKey[], frame: number, L: Layout) => {
  const pts = keys.map((k) => ({ at: k.at, ...lookAt(k, L) }));
  if (frame <= pts[0].at) return pts[0];
  for (let i = 1; i < pts.length; i++) {
    const a = pts[i - 1];
    const b = pts[i];
    if (frame <= b.at) {
      const t = ease((frame - a.at) / Math.max(1, b.at - a.at));
      // Zoom in log space so pushing in and pulling out feel equally fast.
      const z = Math.exp(Math.log(a.z) + (Math.log(b.z) - Math.log(a.z)) * t);
      return { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, z };
    }
  }
  return pts[pts.length - 1];
};

const FootageView: React.FC<{ footage: Footage; w: number; h: number }> = ({ footage, w, h }) => {
  const { fps } = useVideoConfig();
  if (footage.kind === "still") {
    return <Img src={staticFile(footage.src)} style={{ width: w, height: h, display: "block" }} />;
  }
  // The recording is the whole screen: scale it so the mide window fills the frame.
  const vw = w / footage.window.w;
  const vh = h / footage.window.h;
  return (
    <OffthreadVideo
      src={staticFile(footage.src)}
      trimBefore={Math.round(footage.from * fps)}
      playbackRate={footage.rate ?? 1}
      muted
      style={{
        position: "absolute",
        width: vw,
        height: vh,
        left: -footage.window.x * vw,
        top: -footage.window.y * vh,
      }}
    />
  );
};

export const ShotView: React.FC<{ shot: Shot }> = ({ shot }) => {
  const frame = useCurrentFrame();
  const { width, height } = useVideoConfig();
  const u = unit(width, height);
  const L = layout(width, height, shot.footage.aspect);
  const cam = camera(shot.camera, frame, L);

  // The first shot lifts out of the dark, tilted back, as if set down on a desk.
  const lift = useRise(0, 26);
  const rise = shot.enter === "rise";
  const tilt = rise ? interpolate(lift, [0, 1], [24, 0]) : 0;
  const drop = rise ? interpolate(lift, [0, 1], [90 * u, 0]) : 0;
  const scaleIn = rise ? interpolate(lift, [0, 1], [0.9, 1]) : 1;

  // The screenshots have macOS's rounded corners: about 20 px on an 1800 px window.
  const radius = 22 * (L.w / 1800);

  return (
    <AbsoluteFill style={{ overflow: "hidden" }}>
      <Backdrop />
      <AbsoluteFill
        style={{
          transformOrigin: "0 0",
          transform: `translate(${width / 2 - cam.z * cam.x}px, ${height / 2 - cam.z * cam.y}px) scale(${cam.z})`,
        }}
      >
        {/* Caption */}
        <div
          style={{
            position: "absolute",
            left: 0,
            right: 0,
            top: 0,
            height: L.capH,
            display: "flex",
            flexDirection: "column",
            alignItems: "center",
            justifyContent: "center",
            textAlign: "center",
            fontFamily: theme.font,
            gap: 14 * u,
            paddingTop: 10 * u,
          }}
        >
          <RiseIn delay={4}>
            <div
              style={{
                color: theme.accent,
                fontSize: 22 * u,
                fontWeight: 600,
                letterSpacing: "0.14em",
                textTransform: "uppercase",
              }}
            >
              {shot.kicker}
            </div>
          </RiseIn>
          <RiseIn delay={9}>
            <div
              style={{
                color: theme.text,
                fontSize: 56 * u,
                fontWeight: 600,
                letterSpacing: "-0.02em",
                lineHeight: 1.1,
                maxWidth: width * 0.86,
              }}
            >
              <Rich text={shot.title} />
            </div>
          </RiseIn>
        </div>

        {/* Window */}
        <div style={{ position: "absolute", left: L.left, top: L.top, width: L.w, height: L.h, perspective: 1600 }}>
          <div
            style={{
              width: "100%",
              height: "100%",
              position: "relative",
              overflow: "hidden",
              borderRadius: radius,
              transform: `translateY(${drop}px) rotateX(${tilt}deg) scale(${scaleIn})`,
              transformOrigin: "50% 100%",
              opacity: rise ? Math.min(1, lift * 1.6) : 1,
              boxShadow: `0 ${40 * u}px ${120 * u}px rgba(0,0,0,0.55), 0 0 0 1px rgba(255,255,255,0.08)`,
            }}
          >
            <FootageView footage={shot.footage} w={L.w} h={L.h} />
          </div>
        </div>
      </AbsoluteFill>
    </AbsoluteFill>
  );
};
