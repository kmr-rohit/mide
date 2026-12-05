// The script of the video. Every claim on screen is a measured number from
// docs/performance.html or a feature you can see in the footage; keep it that way.
//
// Frames are at 30 fps. Camera keys: `at` is the frame within the shot, x/y the point on the
// mide window to centre on (0..1), z the zoom. Tune them in `npm run studio`.
import recording from "./generated/recording.json";
import type { Beat, CameraKey, Cut, Footage, Shot } from "./types";

const STILL_ASPECT = 1800 / 1131;
const still = (name: string): Footage => ({ kind: "still", src: `stills/${name}.png`, aspect: STILL_ASPECT });

const wide = (at: number): CameraKey => ({ at, z: 1 });
const look = (at: number, x: number, y: number, z: number): CameraKey => ({ at, x, y, z });

const intro: Beat = {
  kind: "intro",
  id: "intro",
  duration: 84,
  lines: ["One million lines.", "**65 ms** to open."],
};

const stats: Beat = {
  kind: "stats",
  id: "stats",
  duration: 105,
  stats: [
    { value: "65 ms", label: "to open 1,000,000 lines" },
    { value: "4.6 ms", label: "of work per keystroke" },
    { value: "0.6%", label: "CPU at idle" },
  ],
  note: "Measured on an Apple M5 Pro with scripts/perf.sh",
};

const outro: Beat = { kind: "outro", id: "outro", duration: 110 };

/** Built from the screenshots in docs/assets: works before anything is recorded. */
export const stillsStory: Beat[] = [
  intro,
  {
    kind: "shot", id: "find", duration: 150, footage: still("find"), enter: "rise",
    kicker: "Find", title: "**1.6 ms** a keystroke, even in a 35 MB file.",
    camera: [wide(0), wide(26), look(60, 0.84, 0.11, 2.4), look(88, 0.84, 0.11, 2.4),
             look(120, 0.3, 0.93, 2.2), look(150, 0.3, 0.93, 2.2)],
  },
  {
    kind: "shot", id: "palette", duration: 110, footage: still("palette"),
    kicker: "Command palette", title: "Every command, **one keystroke** away.",
    camera: [wide(0), wide(24), look(56, 0.5, 0.09, 2.1), look(110, 0.5, 0.09, 2.15)],
  },
  {
    kind: "shot", id: "lsp", duration: 110, footage: still("lsp"),
    kicker: "Language servers", title: "Errors as you type, from the server **you already use**.",
    camera: [wide(0), wide(24), look(58, 0.25, 0.93, 2.6), look(110, 0.25, 0.93, 2.7)],
  },
  {
    kind: "shot", id: "git", duration: 150, footage: still("git"),
    kicker: "Git", title: "History, diffs and staging. **Built in.**",
    camera: [wide(0), wide(24), look(56, 0.3, 0.26, 1.9), look(84, 0.3, 0.26, 1.9),
             look(116, 0.75, 0.42, 1.9), look(150, 0.75, 0.42, 1.95)],
  },
  {
    kind: "shot", id: "terminal", duration: 120, footage: still("terminal"),
    kicker: "Terminal", title: "Run **Claude Code** right beside your code.",
    camera: [wide(0), wide(24), look(58, 0.76, 0.14, 2.3), look(120, 0.76, 0.14, 2.35)],
  },
  stats,
  outro,
];

/** Built from `scripts/demo.sh record`: each shot starts at a mark the script logged. */
const recordedStory = (): Beat[] => {
  if (!recording.available) return [];
  const r = recording as unknown as {
    marks: Record<string, number>;
    window: { x: number; y: number; w: number; h: number };
    aspect: number;
  };
  const clip = (mark: string, lead = 0.3, rate = 1): Footage => ({
    kind: "clip",
    src: "recording/mide-demo.mp4",
    from: Math.max(0, (r.marks[mark] ?? 0) - lead),
    window: r.window,
    aspect: r.aspect,
    rate,
  });
  const shot = (s: Omit<Shot, "kind">): Shot => ({ kind: "shot", ...s });
  return [
    intro,
    shot({
      id: "open", duration: 105, footage: clip("open", 0.2), enter: "rise",
      kicker: "One million lines", title: "A 35 MB file, open in **65 ms**.",
      camera: [wide(0), wide(40), look(105, 0.12, 0.5, 1.35)],
    }),
    shot({
      id: "find", duration: 150, footage: clip("find"),
      kicker: "Find", title: "To the last line, at **1.6 ms** a keystroke.",
      camera: [wide(0), wide(18), look(45, 0.84, 0.11, 2.4), look(110, 0.84, 0.11, 2.4), look(150, 0.5, 0.5, 1.4)],
    }),
    shot({
      id: "multicursor", duration: 150, footage: clip("multicursor", 0.3, 1.25),
      kicker: "Multi-cursor", title: "**⌘D**, ⌘D, ⌘D. Type once.",
      camera: [wide(0), wide(16), look(46, 0.35, 0.14, 2.3), look(150, 0.35, 0.14, 2.3)],
    }),
    shot({
      id: "findinfiles", duration: 120, footage: clip("findinfiles"),
      kicker: "Find in files", title: "The whole project, **streamed** as it searches.",
      camera: [wide(0), wide(20), look(60, 0.5, 0.4, 1.6), look(120, 0.5, 0.4, 1.65)],
    }),
    shot({
      id: "git", duration: 150, footage: clip("git"),
      kicker: "Git", title: "History, diffs and staging. **Built in.**",
      camera: [wide(0), wide(30), look(64, 0.3, 0.26, 1.9), look(92, 0.3, 0.26, 1.9),
               look(122, 0.75, 0.42, 1.9), look(150, 0.75, 0.42, 1.95)],
    }),
    shot({
      id: "terminal", duration: 150, footage: clip("terminal"),
      kicker: "Terminal", title: "A real shell, **docked** where you want it.",
      camera: [wide(0), wide(24), look(60, 0.4, 0.85, 2.0), look(150, 0.4, 0.85, 2.05)],
    }),
    stats,
    outro,
  ];
};

export const story = (source: "auto" | "stills"): Beat[] => {
  const rec = source === "auto" ? recordedStory() : [];
  return rec.length ? rec : stillsStory;
};

/** The cut from one beat into the next: a quick slide between shots, a fade around cards. */
export const cutBetween = (prev: Beat, next: Beat): Cut =>
  prev.kind === "shot" && next.kind === "shot" ? { type: "slide", frames: 16 } : { type: "fade", frames: 18 };

export const totalFrames = (beats: Beat[]) =>
  beats.reduce((sum, b, i) => sum + b.duration - (i > 0 ? cutBetween(beats[i - 1], b).frames : 0), 0);

export const hasMusic = Boolean((recording as { music?: boolean }).music);
