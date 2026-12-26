// Keys held back while a line editor waits, and what an input does with them.

/** A key or a paste held back, to be typed once the editor is there. */
export type Held = { key: string; shift: boolean; ctrl: boolean; meta: boolean } | { paste: string };

/** Keys held back besides the characters: those that edit, move the caret or leave the line. */
const KEYS = new Set(["Enter", "Escape", "Tab", "Backspace", "Delete", "ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End", "F2"]);
/** With Ctrl: save, undo, redo, select all. Others (copy, close the tab) work as usual. */
const MOD_KEYS = new Set(["s", "z", "Z", "y", "a"]);

type Key = Pick<KeyboardEvent, "key" | "shiftKey" | "ctrlKey" | "metaKey" | "altKey">;

export function isHeld(e: Key): boolean {
  if (e.altKey) return false;
  return e.ctrlKey || e.metaKey ? MOD_KEYS.has(e.key) : e.key.length === 1 || KEYS.has(e.key);
}

/** The text of an input and its selection, `from` ≤ `to`; `back` when the selection grows to the left. */
export interface Typed {
  text: string;
  from: number;
  to: number;
  back?: boolean;
}

/** Types `insert` over the selection. */
export function insertText({ text, from, to }: Typed, insert: string): Typed {
  const at = from + insert.length;
  return { text: text.slice(0, from) + insert + text.slice(to), from: at, to: at };
}

/** A key as an input would handle it: characters, deleting, moving the caret; null for any other. */
export function pressKey(input: Typed, e: Key): Typed | null {
  const { text, from: a, to: b } = input;
  const mod = e.ctrlKey || e.metaKey;
  // Shift extends the selection from its fixed end.
  const [fixed, moving] = input.back ? [b, a] : [a, b];
  const moveTo = (to: number): Typed =>
    e.shiftKey ? { text, from: Math.min(fixed, to), to: Math.max(fixed, to), back: to < fixed } : { text, from: to, to };
  if (e.key.length === 1 && !mod) return insertText(input, e.key);
  if (mod && e.key === "a") return { text, from: 0, to: text.length };
  switch (e.key) {
    case "Backspace":
      return insertText(a === b ? { text, from: Math.max(0, a - 1), to: b } : input, "");
    case "Delete":
      return insertText(a === b ? { text, from: a, to: Math.min(text.length, b + 1) } : input, "");
    case "ArrowLeft":
      return moveTo(e.shiftKey ? Math.max(0, moving - 1) : a !== b ? a : Math.max(0, a - 1));
    case "ArrowRight":
      return moveTo(e.shiftKey ? Math.min(text.length, moving + 1) : a !== b ? b : Math.min(text.length, b + 1));
    case "Home":
      return moveTo(0);
    case "End":
      return moveTo(text.length);
  }
  return null;
}
