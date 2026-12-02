// One loupe moves across all three upscaler strips at once and shows the same spot of each
// capture at twice its native pixels. Without this file the strips remain a static comparison.
(() => {
  const group = document.querySelector("[data-loupe]");
  if (!group || !window.matchMedia("(hover: hover) and (pointer: fine)").matches) return;

  const ZOOM = 2;
  const lenses = [...group.querySelectorAll(".strip-image")].map((frame) => {
    const image = frame.querySelector("img");
    const lens = document.createElement("span");
    lens.className = "loupe";
    lens.setAttribute("aria-hidden", "true");
    lens.style.backgroundImage = `url("${image.currentSrc || image.src}")`;
    frame.append(lens);
    return { frame, image, lens };
  });

  const hide = () => group.classList.remove("is-inspecting");
  const inspect = (event) => {
    const box = event.currentTarget.getBoundingClientRect();
    const x = (event.clientX - box.left) / box.width;
    const y = (event.clientY - box.top) / box.height;
    if (x < 0 || x > 1 || y < 0 || y > 1) return hide();
    for (const { frame, image, lens } of lenses) {
      const size = lens.offsetWidth;
      const width = image.naturalWidth * ZOOM;
      const height = image.naturalHeight * ZOOM;
      lens.style.left = `${x * frame.clientWidth - size / 2}px`;
      lens.style.top = `${y * frame.clientHeight - size / 2}px`;
      lens.style.backgroundSize = `${width}px ${height}px`;
      lens.style.backgroundPosition = `${size / 2 - x * width}px ${size / 2 - y * height}px`;
    }
    group.classList.add("is-inspecting");
  };

  for (const { frame } of lenses) {
    frame.addEventListener("pointermove", inspect);
    frame.addEventListener("pointerleave", hide);
  }
  const hint = document.querySelector(".loupe-hint");
  if (hint) hint.hidden = false;
})();
