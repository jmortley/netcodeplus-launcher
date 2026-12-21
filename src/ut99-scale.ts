// ---- UT99 tab: scale to the window -----------------------------------------
//
// The tab is laid out for an area `max-width` wide (ut99.css, #view-ut99) and
// DESIGN_HEIGHT tall. In a larger window that would be a small column with
// empty space around it, so the whole view is zoomed until the area fills what
// the window gives it. A window smaller than the area stays at 1: the layout's
// own narrow rules apply there.
//
// The zoom is also set as `--ut99-zoom`, for the few rules that size against
// the window (`vh`), which a zoomed element would otherwise overshoot.

// Height the installed view needs with its settings cards open.
const DESIGN_HEIGHT = 900;
// Used when the stylesheet's max-width cannot be read.
const DESIGN_WIDTH = 1120;
const MAX_ZOOM = 4;
// `.content::-webkit-scrollbar` in styles.css. Always taken off the width, so
// the zoom does not change when the scrollbar appears or goes.
const SCROLLBAR_WIDTH = 11;

// The zoom at which a `designWidth` x `designHeight` area fits into `width` x
// `height`, never below 1.
export function ut99Zoom(width: number, height: number, designWidth: number, designHeight: number): number {
  const fit = Math.min(width / designWidth, height / designHeight);
  if (!Number.isFinite(fit)) return 1;
  return Math.min(MAX_ZOOM, Math.max(1, Math.floor(fit * 100) / 100));
}

const px = (value: string): number => Number.parseFloat(value) || 0;

export function initUt99Scale(): void {
  const view = document.getElementById("view-ut99");
  const content = view?.closest<HTMLElement>(".content");
  if (!view || !content) return;
  const designWidth = px(getComputedStyle(view).maxWidth) || DESIGN_WIDTH;
  const apply = (): void => {
    const style = getComputedStyle(content);
    const width = content.offsetWidth - px(style.paddingLeft) - px(style.paddingRight) - SCROLLBAR_WIDTH;
    const height = content.offsetHeight - px(style.paddingTop) - px(style.paddingBottom);
    const zoom = String(ut99Zoom(width, height, designWidth, DESIGN_HEIGHT));
    if (view.style.getPropertyValue("--ut99-zoom") === zoom) return;
    view.style.setProperty("zoom", zoom);
    view.style.setProperty("--ut99-zoom", zoom);
  };
  new ResizeObserver(apply).observe(content);
  apply();
}
