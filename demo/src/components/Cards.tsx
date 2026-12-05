import React from "react";
import { AbsoluteFill, Img, interpolate, staticFile, useCurrentFrame, useVideoConfig } from "remotion";
import { theme, unit } from "../theme";
import { Backdrop, Rich, RiseIn, useRise } from "./Common";

const Center: React.FC<{ children: React.ReactNode; gap?: number }> = ({ children, gap = 0 }) => (
  <AbsoluteFill
    style={{
      alignItems: "center",
      justifyContent: "center",
      textAlign: "center",
      fontFamily: theme.font,
      color: theme.text,
      gap,
    }}
  >
    {children}
  </AbsoluteFill>
);

/** Big statement lines, one after another. */
export const Intro: React.FC<{ lines: string[] }> = ({ lines }) => {
  const { width, height } = useVideoConfig();
  const u = unit(width, height);
  return (
    <AbsoluteFill>
      <AbsoluteFill style={{ background: theme.night }} />
      <Center gap={10 * u}>
        {lines.map((line, i) => (
          <RiseIn key={i} delay={6 + i * 26}>
            <div style={{ fontSize: 110 * u, fontWeight: 700, letterSpacing: "-0.035em", lineHeight: 1.05 }}>
              <Rich text={line} />
            </div>
          </RiseIn>
        ))}
      </Center>
    </AbsoluteFill>
  );
};

/** Parse "4.6 ms" into a number to count up to and the text around it. */
const parse = (v: string) => {
  const m = v.match(/^([^0-9]*)([0-9][0-9,]*\.?[0-9]*)(.*)$/);
  if (!m) return null;
  const n = Number(m[2].replace(/,/g, ""));
  const decimals = m[2].includes(".") ? m[2].split(".")[1].length : 0;
  return { pre: m[1], n, decimals, post: m[3] };
};

const Counter: React.FC<{ value: string; delay: number }> = ({ value, delay }) => {
  const p = useRise(delay, 40);
  const v = parse(value);
  if (!v) return <>{value}</>;
  // Count down from three times the value: the number settles, it does not climb.
  const shown = interpolate(Math.min(p, 1), [0, 1], [v.n * 3, v.n]);
  return (
    <>
      {v.pre}
      {shown.toFixed(v.decimals)}
      {v.post}
    </>
  );
};

export const Stats: React.FC<{ stats: { value: string; label: string }[]; note: string }> = ({ stats, note }) => {
  const { width, height } = useVideoConfig();
  const u = unit(width, height);
  const square = width / height < 1.3;
  return (
    <AbsoluteFill>
      <Backdrop />
      <Center gap={(square ? 40 : 70) * u}>
        <div
          style={{
            display: "flex",
            flexDirection: square ? "column" : "row",
            gap: (square ? 44 : 110) * u,
            alignItems: "center",
          }}
        >
          {stats.map((s, i) => (
            <RiseIn key={s.label} delay={6 + i * 10}>
              <div style={{ display: "flex", flexDirection: "column", alignItems: "center", gap: 8 * u }}>
                <div
                  style={{
                    fontSize: 104 * u,
                    fontWeight: 700,
                    letterSpacing: "-0.03em",
                    color: theme.accent,
                    fontVariantNumeric: "tabular-nums",
                  }}
                >
                  <Counter value={s.value} delay={6 + i * 10} />
                </div>
                <div style={{ fontSize: 28 * u, color: theme.text, fontWeight: 500 }}>{s.label}</div>
              </div>
            </RiseIn>
          ))}
        </div>
        <RiseIn delay={44}>
          <div style={{ fontSize: 20 * u, color: theme.muted }}>{note}</div>
        </RiseIn>
      </Center>
    </AbsoluteFill>
  );
};

export const Outro: React.FC = () => {
  const frame = useCurrentFrame();
  const { width, height } = useVideoConfig();
  const u = unit(width, height);
  const pop = useRise(4, 14);
  return (
    <AbsoluteFill>
      <Backdrop />
      <Center gap={22 * u}>
        <Img
          src={staticFile("icon.png")}
          style={{
            width: 190 * u,
            height: 190 * u,
            transform: `scale(${interpolate(pop, [0, 1], [0.6, 1])}) translateY(${Math.sin(frame / 22) * 3 * u}px)`,
            opacity: Math.min(1, pop * 2),
            filter: `drop-shadow(0 ${24 * u}px ${48 * u}px rgba(0,0,0,0.5))`,
          }}
        />
        <RiseIn delay={12}>
          <div style={{ fontSize: 120 * u, fontWeight: 700, letterSpacing: "-0.04em", lineHeight: 1 }}>mide</div>
        </RiseIn>
        <RiseIn delay={20}>
          <div style={{ fontSize: 34 * u, fontWeight: 500, color: theme.text, maxWidth: width * 0.8 }}>
            A native code editor for macOS, written in Rust.
          </div>
        </RiseIn>
        <RiseIn delay={30}>
          <div style={{ fontSize: 28 * u, fontWeight: 600, color: theme.accent, marginTop: 18 * u }}>
            kmr-rohit.github.io/mide
          </div>
        </RiseIn>
      </Center>
    </AbsoluteFill>
  );
};
