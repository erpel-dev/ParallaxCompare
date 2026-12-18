import { onDestroy } from "svelte";

/** One short-lived cue per view. A later action supersedes the earlier one.
 * Keep the marker a little longer than the animation, even with motion off. */
export class Feedback<T> {
  value = $state.raw<T | null>(null);
  private timer?: ReturnType<typeof setTimeout>;
  private closed = false;

  constructor() {
    onDestroy(() => {
      this.closed = true;
      clearTimeout(this.timer);
    });
  }

  show(value: T | null) {
    if (this.closed) return;
    clearTimeout(this.timer);
    this.value = value;
    if (value) this.timer = setTimeout(() => (this.value = null), 950);
  }
}
