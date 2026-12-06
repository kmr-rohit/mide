// mide home page: motion toggle, install tabs, copy, reveal, counters and the scroll-driven loop.
const root = document.documentElement;
const motionOn = () => root.dataset.motion !== "off";

// motion toggle
const mb = document.getElementById("motion");
const syncMotion = () => { mb.textContent = "Motion: " + (motionOn() ? "on" : "off"); mb.setAttribute("aria-pressed", String(!motionOn())); };
syncMotion();
mb.addEventListener("click", () => {
  root.dataset.motion = motionOn() ? "off" : "on";
  localStorage.setItem("motion", root.dataset.motion);
  const v = document.querySelector("video");
  motionOn() ? v.play() : v.pause();
  syncMotion();
});
if (!motionOn()) document.querySelector("video").removeAttribute("autoplay");

// install tabs and copy buttons
document.querySelectorAll("[data-tabs]").forEach((box) => {
  const tabs = box.querySelectorAll('[role="tab"]');
  tabs.forEach((t) => t.addEventListener("click", () => {
    tabs.forEach((o) => { const on = o === t; o.setAttribute("aria-selected", on); o.tabIndex = on ? 0 : -1; document.getElementById(o.getAttribute("aria-controls")).hidden = !on; });
  }));
});
document.querySelectorAll("[data-copy]").forEach((b) => b.addEventListener("click", () => {
  const panel = [...b.closest(".install").querySelectorAll(".cmd")].find((p) => !p.hidden);
  navigator.clipboard.writeText(panel.querySelector("[data-text]").textContent);
  b.textContent = "Copied"; setTimeout(() => (b.textContent = "Copy"), 1400);
}));

// reveal on scroll, and count the numbers down to their value
const count = (el) => {
  const target = parseFloat(el.dataset.count), dec = (el.dataset.count.split(".")[1] || "").length;
  const unit = el.querySelector("small").outerHTML, t0 = performance.now();
  const tick = (t) => {
    const p = Math.min(1, (t - t0) / 900), e = 1 - Math.pow(1 - p, 3);
    el.innerHTML = (target * (3 - 2 * e)).toFixed(dec) + unit;
    if (p < 1) requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
};
const io = new IntersectionObserver((es) => es.forEach((e) => {
  if (!e.isIntersecting) return;
  e.target.classList.add("in");
  if (motionOn()) e.target.querySelectorAll("[data-count]").forEach(count);
  io.unobserve(e.target);
}), { threshold: 0.2 });
document.querySelectorAll(".rise, .showcase").forEach((el) => io.observe(el));

// the loop: whichever step is in the middle of the screen drives the sticky stage
const steps = [...document.querySelectorAll(".step")];
const shots = [...document.querySelectorAll(".stage .shots img")];
const bars = [...document.querySelectorAll(".progress i")];
const names = ["find", "command palette", "language server", "git", "terminal"];
const show = (i) => {
  steps.forEach((s, j) => s.classList.toggle("on", j === i));
  shots.forEach((s, j) => s.classList.toggle("on", j === i));
  bars.forEach((b, j) => b.classList.toggle("on", j <= i));
  document.getElementById("stage-label").textContent = names[i];
};
const so = new IntersectionObserver((es) => es.forEach((e) => e.isIntersecting && show(+e.target.dataset.i)), { rootMargin: "-45% 0px -45% 0px" });
steps.forEach((s) => so.observe(s));
show(0);
