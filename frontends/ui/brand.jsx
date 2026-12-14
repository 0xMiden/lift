import small from "./assets/lift-learning-36.png";
import small2x from "./assets/lift-learning-72.png";
import large from "./assets/lift-learning-96.png";
import large2x from "./assets/lift-learning-192.png";
import miden from "./assets/miden-logo.png";

// The LiFT Learning logo, as supplied: a raster image cut from a screenshot, so it is shown
// small, with a second file for high-density screens. It already reads "LiFT", so no wordmark
// stands next to it.
export function Logo({ large: big = false }) {
  const [one, two, size] = big ? [large, large2x, 96] : [small, small2x, 36];
  return (
    <img className="logo" src={one.src} srcSet={`${one.src} 1x, ${two.src} 2x`} width={size} height={size} alt="LiFT Learning" />
  );
}

export function Brand() {
  return (
    <div className="brand">
      <img className="logo" src={miden.src} width={110} height={34} alt="Miden" />
      <span className="brand-plus" aria-hidden="true">+</span>
      <Logo />
    </div>
  );
}
