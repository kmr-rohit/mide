import { fade } from "@remotion/transitions/fade";
import { slide } from "@remotion/transitions/slide";
import { linearTiming, springTiming, TransitionSeries } from "@remotion/transitions";
import React from "react";
import { AbsoluteFill, Audio, interpolate, staticFile, useVideoConfig } from "remotion";
import { Intro, Outro, Stats } from "./components/Cards";
import { ShotView } from "./components/ShotView";
import { cutBetween, hasMusic, story } from "./story";
import { theme } from "./theme";
import type { Beat } from "./types";

export type LaunchProps = { source: "auto" | "stills" };

const BeatView: React.FC<{ beat: Beat }> = ({ beat }) => {
  switch (beat.kind) {
    case "shot":
      return <ShotView shot={beat} />;
    case "intro":
      return <Intro lines={beat.lines} />;
    case "stats":
      return <Stats stats={beat.stats} note={beat.note} />;
    case "outro":
      return <Outro />;
  }
};

export const Launch: React.FC<LaunchProps> = ({ source }) => {
  const beats = story(source);
  const { durationInFrames } = useVideoConfig();
  const items: React.ReactNode[] = [];
  beats.forEach((beat, i) => {
    if (i > 0) {
      const cut = cutBetween(beats[i - 1], beat);
      items.push(
        cut.type === "slide" ? (
          <TransitionSeries.Transition
            key={`cut-${beat.id}`}
            presentation={slide({ direction: "from-right" })}
            timing={springTiming({ config: { damping: 200 }, durationInFrames: cut.frames })}
          />
        ) : (
          <TransitionSeries.Transition
            key={`cut-${beat.id}`}
            presentation={fade()}
            timing={linearTiming({ durationInFrames: cut.frames })}
          />
        ),
      );
    }
    items.push(
      <TransitionSeries.Sequence key={beat.id} durationInFrames={beat.duration}>
        <BeatView beat={beat} />
      </TransitionSeries.Sequence>,
    );
  });

  return (
    <AbsoluteFill style={{ background: theme.night }}>
      <TransitionSeries>{items}</TransitionSeries>
      {hasMusic && (
        <Audio
          src={staticFile("music.mp3")}
          volume={(f) =>
            interpolate(f, [0, 20, durationInFrames - 45, durationInFrames], [0, 0.8, 0.8, 0], {
              extrapolateLeft: "clamp",
              extrapolateRight: "clamp",
            })
          }
        />
      )}
    </AbsoluteFill>
  );
};
