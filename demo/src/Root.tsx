import React from "react";
import { Composition } from "remotion";
import { Launch, type LaunchProps } from "./Launch";
import { story, totalFrames } from "./story";
import { FPS } from "./theme";

// Launch uses the recording from scripts/demo.sh when there is one, else the screenshots.
// LaunchStills always uses the screenshots. LaunchSquare is Launch at 1:1, for social feeds.
export const Root: React.FC = () => (
  <>
    <Composition
      id="Launch"
      component={Launch}
      width={1920}
      height={1080}
      fps={FPS}
      durationInFrames={totalFrames(story("auto"))}
      defaultProps={{ source: "auto" } satisfies LaunchProps}
    />
    <Composition
      id="LaunchSquare"
      component={Launch}
      width={1080}
      height={1080}
      fps={FPS}
      durationInFrames={totalFrames(story("auto"))}
      defaultProps={{ source: "auto" } satisfies LaunchProps}
    />
    <Composition
      id="LaunchStills"
      component={Launch}
      width={1920}
      height={1080}
      fps={FPS}
      durationInFrames={totalFrames(story("stills"))}
      defaultProps={{ source: "stills" } satisfies LaunchProps}
    />
  </>
);
