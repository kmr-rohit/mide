// Gathers what the video is made from into public/, and writes src/generated/recording.json.
//
//   stills     docs/assets/shot-*.png and the app icon (always)
//   recording  dist/demo/mide-demo.mov and dist/demo/demo.json, from `scripts/demo.sh record`
//   music      demo/music.mp3, if you add one (any track you have the rights to)
//
// When a recording exists, the Launch video uses it; otherwise it is built from the stills.
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const demo = join(dirname(fileURLToPath(import.meta.url)), "..");
const repo = join(demo, "..");
const pub = join(demo, "public");
const gen = join(demo, "src", "generated");
for (const d of [join(pub, "stills"), join(pub, "recording"), gen]) mkdirSync(d, { recursive: true });

const newer = (src, dst) => !existsSync(dst) || statSync(src).mtimeMs > statSync(dst).mtimeMs;
const copy = (src, dst) => newer(src, dst) && copyFileSync(src, dst);

for (const s of ["find", "palette", "lsp", "git", "terminal"]) {
  copy(join(repo, "docs/assets", `shot-${s}.png`), join(pub, "stills", `${s}.png`));
}
copy(join(repo, "assets/macos/mide-1024.png"), join(pub, "icon.png"));

const music = join(demo, "music.mp3");
if (existsSync(music)) copy(music, join(pub, "music.mp3"));

const mov = join(repo, "dist/demo/mide-demo.mov");
const meta = join(repo, "dist/demo/demo.json");
const mp4 = join(pub, "recording", "mide-demo.mp4");
let recording = { available: false };

if (existsSync(mov) && existsSync(meta)) {
  if (newer(mov, mp4)) {
    console.log("Converting the recording to H.264 (once per new recording)...");
    execFileSync(
      join(demo, "node_modules/.bin/remotion"),
      ["ffmpeg", "-y", "-i", mov, "-c:v", "libx264", "-crf", "16", "-preset", "slow",
       "-pix_fmt", "yuv420p", "-an", "-movflags", "+faststart", mp4],
      { stdio: "inherit" },
    );
  }
  const m = JSON.parse(readFileSync(meta, "utf8"));
  // The window's place on the screen, as fractions of the screen, so it lines up with the
  // video at any Retina scale.
  recording = {
    available: true,
    marks: m.marks,
    window: {
      x: m.window.x / m.screen.w,
      y: m.window.y / m.screen.h,
      w: m.window.w / m.screen.w,
      h: m.window.h / m.screen.h,
    },
    aspect: m.window.w / m.window.h,
  };
  console.log(`Using the recording (${Object.keys(m.marks).length} marks).`);
} else {
  console.log("No recording in dist/demo: building the video from the screenshots.");
}

writeFileSync(
  join(gen, "recording.json"),
  JSON.stringify({ ...recording, music: existsSync(join(pub, "music.mp3")) }, null, 2) + "\n",
);
