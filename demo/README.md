# mide product video

The launch video, made with [Remotion](https://www.remotion.dev) (React for video). Every
camera move, caption and cut is code in `src/`, so the video can be rendered again whenever
the app changes.

```sh
cd demo
npm install
npm run studio          # preview and tweak in the browser, frame by frame
npm run render          # out/mide-launch.mp4         1920x1080
npm run render:square   # out/mide-launch-square.mp4  1080x1080, for social feeds
npm run render:gif      # out/mide-launch.gif
```

No ffmpeg install is needed: Remotion ships its own.

## Footage

Without a recording, the video is built from the screenshots in `docs/assets`. To cut it from
real footage instead, record the scripted demo from the repo root:

```sh
scripts/demo.sh play      # rehearse
scripts/demo.sh record    # writes dist/demo/mide-demo.mov and dist/demo/demo.json
```

`demo.json` says where the mide window was on the screen and when each step began, so
`npm run render` picks the recording up, frames the window and starts each shot at its step.
For the sharpest zooms, record on a Retina display, with a large editor font, the Dock hidden
and Do Not Disturb on.

## Editing the story

`src/story.ts` is the script: the beats in order, their length in frames (30 fps), the
captions, and camera keys (`look(frame, x, y, zoom)`, where x and y are fractions of the mide
window). Keep the rules the video is built on: one idea per shot, one font, two colours, and
every caption either a feature on screen or a number from `docs/performance.html`.

## Music

Put a track you have the rights to at `demo/music.mp3`; it is mixed in and faded at both ends.

Remotion is free for individuals and companies of up to three people; see its license.
