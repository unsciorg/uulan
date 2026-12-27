// Where the picture is in the window: fitted, zoomed, moved. As the Android app's PictureLayout.kt.

const MAX_ZOOM = 4, MAX_FILL = 8;
const clamp = (v, a, b) => Math.min(Math.max(v, a), b);

export class Layout {
  /** The window's part for the picture, the picture, and what lies over that part at its right and
   * its bottom (a phone's toolbar, panel, keyboard). */
  view = { w: 0, h: 0 };
  picture = { w: 0, h: 0 };
  right = 0;
  bottom = 0;
  zoom = 1;
  x = 0;
  y = 0;

  get open() {
    return { w: Math.max(1, this.view.w - this.right), h: Math.max(1, this.view.h - this.bottom) };
  }

  get zoomed() {
    return this.zoom > 1.02;
  }

  fitted() {
    const { w: pw, h: ph } = this.picture.w ? this.picture : { w: 16, h: 9 };
    // Pixel for pixel where it is as good as that.
    const dpr = window.devicePixelRatio, one = 1 / dpr;
    let k = Math.min(this.view.w / pw, this.view.h / ph);
    if (Math.abs(k - one) * Math.max(pw, ph) < 2 * one) k = one;
    const w = pw * k, h = ph * k, centred = (this.view.w - w) / 2;
    // The black at its left makes room for what is at the right.
    const x = this.right > 0 ? Math.min(centred, Math.max(0, this.view.w - this.right - w)) : centred;
    return { x, y: (this.view.h - h) / 2, w, h };
  }

  shown() {
    const f = this.fitted(), w = f.w * this.zoom, h = f.h * this.zoom;
    const dpr = window.devicePixelRatio, whole = (v) => Math.round(v * dpr) / dpr;
    return { x: whole(f.x - (w - f.w) / 2 + this.x), y: whole(f.y - (h - f.h) / 2 + this.y), w, h };
  }

  /** The zoom at which no black is left. */
  fillZoom() {
    const f = this.fitted();
    return f.w ? Math.max(1, this.view.w / f.w, this.view.h / f.h) : 1;
  }

  get maxZoom() {
    return Math.min(MAX_FILL, Math.max(MAX_ZOOM, this.fillZoom()));
  }

  clamp() {
    this.zoom = clamp(this.zoom, 1, this.maxZoom);
    const f = this.fitted(), { view, open } = this;
    const along = (at, size, all, free, moved) => {
      const to = size <= free ? Math.min(at, Math.max(0, free - size)) : clamp(at + moved, free - size, 0);
      return to - at;
    };
    const w = f.w * this.zoom, h = f.h * this.zoom;
    this.x = along(f.x - (w - f.w) / 2, w, view.w, open.w, this.x);
    this.y = along(f.y - (h - f.h) / 2, h, view.h, open.h, this.y);
  }

  /** There is more of it than can be seen. */
  movable() {
    const f = this.fitted(), { open } = this;
    return f.w * this.zoom > open.w + 0.5 || f.h * this.zoom > open.h + 0.5;
  }

  /** A spot of the picture (0..1 both ways) moved just enough to be seen, with `margin` around it. */
  bringIntoSight(fx, fy, margin) {
    const s = this.shown(), { open } = this;
    const x = s.x + fx * s.w, y = s.y + fy * s.h, mx = Math.min(margin, open.w / 4), my = Math.min(margin, open.h / 4);
    this.x += Math.max(mx - x, 0) + Math.min(open.w - mx - x, 0);
    this.y += Math.max(my - y, 0) + Math.min(open.h - my - y, 0);
    this.clamp();
  }

  /** The spot of the picture in the middle of the window. */
  centre() {
    return this.toRemote(this.view.w / 2, this.view.h / 2);
  }

  /** Zooms with a spot of the picture in the middle of what can be seen. */
  zoomAt(zoom, cx, cy) {
    this.zoom = clamp(zoom, 1, this.maxZoom);
    const f = this.fitted(), { open } = this;
    this.x = f.w * this.zoom * (0.5 - cx) + (open.w / 2 - (f.x + f.w / 2));
    this.y = f.h * this.zoom * (0.5 - cy) + (open.h / 2 - (f.y + f.h / 2));
    this.clamp();
  }

  whole() {
    this.zoom = 1;
    this.x = this.y = 0;
    this.clamp();
  }

  /** The window has another size (a phone turned). A zoomed picture keeps its size on the glass,
   * around the same spot: its zoom meant something else in the old shape. */
  resize(w, h) {
    const seen = this.zoomed && this.view.w > 0 ? this.centre() : null, before = this.shown().w;
    this.view = { w, h };
    if (!seen) return this.clamp();
    const zoom = before / Math.max(1, this.fitted().w);
    this.zoomAt(zoom < 1.04 ? 1 : zoom, ...seen);
  }

  /** The picture has another size: sharper or coarser, or another display's. */
  take(w, h) {
    const old = this.picture.h ? this.picture.w / this.picture.h : 0;
    this.picture = { w, h };
    // A zoom made for another display's shape means nothing here.
    if (Math.abs(w / h - old) > 0.03) this.whole();
    this.clamp();
  }

  /** A point of the window as a place in the picture, 0..1. */
  toRemote(x, y) {
    const s = this.shown();
    return s.w ? [clamp((x - s.x) / s.w, 0, 1), clamp((y - s.y) / s.h, 0, 1)] : [0.5, 0.5];
  }
}

export const u16 = (v) => Math.round(clamp(v, 0, 1) * 65535);
