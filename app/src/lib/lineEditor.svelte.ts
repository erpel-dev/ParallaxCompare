// The editor of one line, in the text view and in the merge result. It is in one
// of five states:
//
//   closed ──open──▶ opening ──drawn──▶ typing ──send──▶ sending ──settle──▶ placing ──place──▶ opening
//
//   closed    No line is edited.
//   opening   A line was chosen; its input is not drawn (or drawn again) yet.
//   typing    The input has the caret.
//   sending   An edit that moves the caret (Enter, joining lines, leaving a changed
//             line for another) is on its way. Its line stays shown, read-only.
//   placing   The edit is done, or none was needed; the row the caret goes to is
//             not loaded yet.
//
// A failed edit goes back from sending to typing, with what was typed. Closing is
// possible from every state, and then also stops an edit on its way from opening
// the editor again.
//
// Keys and pastes are held back in all states but closed and typing, and typed in
// order into the editor where it ends up: else they would go to the line edited
// before, or be lost while no input is there.

import { tick, untrack } from "svelte";
import { insertText, isHeld, pressKey, type Held, type Typed } from "./lineKeys";

/** A line that can be edited: where it is, and its text before the edit. */
interface Line {
  text: string;
}

export type EditorState<L extends Line, Target, Answer> =
  | { name: "closed" }
  /** `again`: the input was drawn before, and scrolled away or replaced since. */
  | { name: "opening"; line: L; from: number; to: number; again: boolean }
  | { name: "typing"; line: L }
  /** `line` is null when the line is not shown any more; `next` says where the caret goes after the edit. */
  | { name: "sending"; id: number; line: L | null; next: (answer: Answer) => Target | null }
  | { name: "placing"; target: Target };

/** What the editor asks of the view that shows it. */
interface View<L, Target> {
  /** The row for the caret: null when there is none, undefined while its rows are loading. */
  find(target: Target): number | null | undefined;
  /** Opens the editor on that row, with `LineEditor.open`, unless it cannot be edited. */
  openAt(row: number, target: Target): void;
  /** Scrolls a line into view, so that its input is drawn. */
  reveal(line: L): void;
  /** Takes the keyboard focus from an input that goes away. */
  focus(): void;
  /** The focus went elsewhere: sends the line and closes the editor. */
  leave(): void;
  /** A held key or paste, once it can be handled: `typing` in the editor, or else in the view. */
  key(e: KeyboardEvent, typing: boolean): void;
  paste(text: string, typing: boolean): void;
}

export class LineEditor<L extends Line, Target, Answer> {
  private shown = $state.raw<EditorState<L, Target, Answer>>({ name: "closed" });
  /** The same, not reactive: while Svelte takes an input away, `shown` reads as it was before. */
  private now: EditorState<L, Target, Answer> = { name: "closed" };
  /** What the input holds. */
  draft = $state("");
  /** Keys and pastes held back, see above. */
  held = $state.raw<Held[]>([]);
  /** The input while it is drawn. */
  private input: HTMLInputElement | null = null;
  private sent = 0;

  constructor(private view: View<L, Target>) {}

  get state(): EditorState<L, Target, Answer> {
    return this.shown;
  }

  private enter(next: EditorState<L, Target, Answer>) {
    this.now = this.shown = next;
  }

  /** The line whose input is shown, or will be as soon as it is drawn. */
  get line(): L | null {
    const s = this.state;
    return s.name === "opening" || s.name === "typing" || s.name === "sending" ? s.line : null;
  }

  /** The line, when it can be typed in and sent. */
  get openLine(): L | null {
    return this.state.name === "sending" ? null : this.line;
  }

  /** The line was typed in, and not sent yet. */
  get changed(): boolean {
    return !!this.openLine && this.draft !== this.openLine.text;
  }

  /** An edit is on its way, or the caret's row is being loaded: rows can move, so clicks on them do not count. */
  get busy(): boolean {
    return this.state.name === "sending" || this.state.name === "placing";
  }

  /** Work that would be lost now: the line typed in, an edit on its way, or held-back keys. */
  get unsaved(): boolean {
    return this.changed || this.state.name === "sending" || this.held.length > 0;
  }

  private get holds(): boolean {
    return this.busy || this.state.name === "opening";
  }

  /** The input's text and selection. */
  get typed(): Typed {
    const el = this.input;
    const end = this.draft.length;
    return { text: this.draft, from: el?.selectionStart ?? end, to: el?.selectionEnd ?? end, back: el?.selectionDirection === "backward" };
  }

  // ---- transitions ----

  /** Starts editing `line` with the caret at `col` (the end without), typing `insert` there. */
  open(line: L, col = line.text.length, insert = "") {
    const start = insertText({ text: line.text, from: Math.min(col, line.text.length), to: Math.min(col, line.text.length) }, insert);
    this.draft = start.text;
    const opening = { name: "opening", line, from: start.from, to: start.to, again: false } as const;
    this.enter(opening);
    tick().then(() => {
      if (this.state !== opening) return;
      // The same input goes on when its row stays; one not drawn is out of view.
      if (this.input?.isConnected) this.drawn(this.input);
      else this.view.reveal(line);
    });
  }

  /** The input is there: it takes the focus and the caret. */
  private drawn(el: HTMLInputElement) {
    const s = this.state;
    if (s.name !== "opening") return;
    el.value = this.draft;
    // An input scrolled back into view does not take the focus from another field.
    const other = document.activeElement;
    if (!(s.again && other !== el && (other instanceof HTMLInputElement || other instanceof HTMLTextAreaElement))) el.focus();
    el.setSelectionRange(Math.min(s.from, this.draft.length), Math.min(s.to, this.draft.length));
    this.enter({ name: "typing", line: s.line });
    this.replayLater();
  }

  /** Attach to the input of the line editor. */
  attach = (el: HTMLInputElement) => {
    // Runs once per input drawn, not again when the state it reads changes.
    untrack(() => {
      this.input = el;
      this.drawn(el);
    });
    return () => {
      if (this.input !== el) return;
      const s = this.now;
      // Its row was fetched again or scrolled away; the line is still being edited.
      if (s.name === "typing") {
        const { from, to } = this.typed;
        this.enter({ name: "opening", line: s.line, from, to, again: true });
        // If the focus went with it, the view gets the keys meanwhile, and holds them.
        tick().then(() => document.activeElement === document.body && this.view.focus());
      }
      this.input = null;
    };
  };

  /** The input lost the focus. Looked at a moment later, as one taken away with its row reports that, too. */
  blur = (e: FocusEvent) => {
    const el = e.currentTarget;
    queueMicrotask(() => {
      if (this.input && this.input === el && this.input.isConnected && this.state.name === "typing") this.view.leave();
    });
  };

  /**
   * An edit is sent after which typing goes on where `next` says. With `leave`, the
   * line is not shown any more. Returns what `settle` is called with.
   */
  send(next: (answer: Answer) => Target | null, leave = false): number {
    this.go({ name: "sending", id: ++this.sent, line: leave ? null : this.line, next });
    return this.sent;
  }

  /** The edit is answered, `undefined` when it failed. Call `place` once the new rows are there. */
  settle(id: number, answer: Answer | undefined) {
    const s = this.state;
    if (s.name !== "sending" || s.id !== id) return;
    if (answer !== undefined) {
      const target = s.next(answer);
      if (target) this.go({ name: "placing", target });
      else this.close();
      return;
    }
    if (!s.line) this.close();
    else if (this.input?.isConnected) this.enter({ name: "typing", line: s.line });
    else this.enter({ name: "opening", line: s.line, from: this.draft.length, to: this.draft.length, again: true });
    this.replayLater();
  }

  /** Moves the caret to another line, without an edit. */
  moveTo(target: Target) {
    this.go({ name: "placing", target });
    this.place();
  }

  /** Opens the editor at the wanted row, if that is loaded. Call whenever rows arrive. */
  place() {
    const s = this.state;
    if (s.name !== "placing") return;
    const row = this.view.find(s.target);
    if (row === undefined) return;
    this.enter({ name: "closed" });
    if (row !== null) this.view.openAt(row, s.target);
    // Not found or not editable: the held keys go to the view, rather than being held for good.
    if (this.now.name === "closed") this.replayLater();
  }

  /** Leaves the line; what was typed and not sent is dropped. */
  close() {
    const s = this.state;
    // The edit on its way still holds the keys, as it moves rows.
    this.go(s.name === "sending" ? { ...s, line: null, next: () => null } : { name: "closed" });
    if (this.now.name === "closed") this.replayLater();
  }

  /** Forgets everything: the view shows other files. */
  reset() {
    this.held = [];
    this.go({ name: "closed" });
  }

  /** Enters a state; the view takes the focus of an input that goes with the old one. */
  private go(next: EditorState<L, Target, Answer>) {
    const focused = !!this.input && document.activeElement === this.input;
    this.enter(next);
    if (focused && !this.line) this.view.focus();
  }

  // ---- typing ahead ----

  /** Holds a key back while the editor waits; true when it did. */
  hold(e: KeyboardEvent): boolean {
    if (!this.holds || !isHeld(e)) return false;
    this.keep({ key: e.key, shift: e.shiftKey, ctrl: e.ctrlKey, meta: e.metaKey }, e);
    return true;
  }

  holdPaste(e: ClipboardEvent): boolean {
    if (!this.holds) return false;
    this.keep({ paste: e.clipboardData?.getData("text/plain") ?? "" }, e);
    return true;
  }

  private keep(held: Held, e: Event) {
    this.held = [...this.held, held];
    e.preventDefault();
    e.stopPropagation();
    // Typing goes on in a line that was scrolled away: it comes back into view.
    if (this.state.name === "opening") this.view.reveal(this.state.line);
  }

  private replayLater() {
    if (this.held.length) tick().then(() => this.replay());
  }

  /** Types the held keys; stops when one of them makes the editor wait again. */
  private replay() {
    while (this.held.length && !this.holds) {
      const [next, ...rest] = this.held;
      this.held = rest;
      const typing = this.state.name === "typing";
      if ("paste" in next) {
        this.view.paste(next.paste, typing);
        continue;
      }
      const e = new KeyboardEvent("keydown", { key: next.key, shiftKey: next.shift, ctrlKey: next.ctrl, metaKey: next.meta, cancelable: true });
      this.view.key(e, typing);
      if (!typing || e.defaultPrevented) continue;
      // What the input itself does with a key the editor leaves to it.
      const typed = pressKey(this.typed, e);
      if (typed) this.set(typed);
    }
  }

  /** Types `text` over the selection. */
  insert(text: string) {
    this.set(insertText(this.typed, text));
  }

  /** Sets the input's text and selection at once, not waiting for the binding. */
  private set({ text, from, to, back }: Typed) {
    this.draft = text;
    if (!this.input) return;
    this.input.value = text;
    this.input.setSelectionRange(from, to, back ? "backward" : "forward");
  }
}
