/** A point on the mide window (0..1 across, 0..1 down) to look at, and how far to zoom in.
 *  A key without x and y is the wide shot: the whole window under its caption. */
export type CameraKey = { at: number; z: number; x?: number; y?: number };

/** Where a fraction of the frame sits, each value 0..1. */
export type Rect = { x: number; y: number; w: number; h: number };

export type Footage =
  | { kind: "still"; src: string; aspect: number }
  | { kind: "clip"; src: string; from: number; window: Rect; aspect: number; rate?: number };

export type Shot = {
  kind: "shot";
  id: string;
  duration: number;
  footage: Footage;
  camera: CameraKey[];
  kicker: string;
  /** Wrap the words to light up in **double stars**. */
  title: string;
  enter?: "rise";
};

export type Card =
  | { kind: "intro"; id: string; duration: number; lines: string[] }
  | { kind: "stats"; id: string; duration: number; stats: { value: string; label: string }[]; note: string }
  | { kind: "outro"; id: string; duration: number };

export type Beat = Shot | Card;

/** How a beat hands over to the next one. */
export type Cut = { type: "fade" | "slide"; frames: number };
