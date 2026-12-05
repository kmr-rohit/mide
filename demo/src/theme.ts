// One font, two colours: the site's text and its amber highlight. The teal is only a glow
// in the backdrop. Values come from site-src/assets/style.css.
export const theme = {
  night: "#0b0e10",
  glow: "#5fb3b3",
  text: "#e8ebed",
  muted: "#a3adb8",
  accent: "#fac863",
  font: '-apple-system, "SF Pro Display", "Helvetica Neue", system-ui, sans-serif',
};

export const FPS = 30;

/** Scale for type and spacing: 1 at 1920x1080, 0.75 for a 1080 square. */
export const unit = (w: number, h: number) => Math.sqrt((w * h) / (1920 * 1080));
