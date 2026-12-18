import { onDestroy } from "svelte";

/** One short-lived cue per view. A later action supersedes the earlier one.
 * Keep the marker a little longer than the animation, even with motion off. */
export class Feedback<T> {
  value = $state.raw<T | null>(null);
  // Virtual rows reuse cells. A fresh animation name restarts even a
  // second cue of the same kind while the previous marker is still up.
  animation = $state("cue-highlight");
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
    if (value) {
      this.animation = this.animation === "cue-highlight" ? "cue-replay" : "cue-highlight";
      this.timer = setTimeout(() => (this.value = null), 950);
    }
  }
}
