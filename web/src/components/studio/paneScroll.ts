export const LATEST_THRESHOLD = 80;

/** While an answer streams, a new line can arrive before the scroll event for the last one, so only a move up stops following.
 * `goingUp`: the reader just used the wheel, a key or the scroll bar, so the first pixel counts. Else the next line would pull a slow Page Up down again. */
export const followsLatest = (following: boolean, live: boolean, gap: number, top: number, lastTop: number, goingUp = false) =>
  !(live && goingUp && top < lastTop && gap >= 1) && (gap <= (live ? 3 : LATEST_THRESHOLD) || (following && (live ? top >= lastTop : top === lastTop)));

/** Keys that can move a pane up. Tab does it by moving the focus, also out of a text field. */
export const scrollsUp = (e: Pick<KeyboardEvent, 'key' | 'shiftKey'>, inText = false) =>
  e.key === 'Tab' || (!inText && (e.key === 'PageUp' || e.key === 'Home' || e.key === 'ArrowUp' || (e.key === ' ' && e.shiftKey)));

/** Reports an element's width now and on every change. Used around scrolling content in place of a container query, where WebKit lays new rows out in two steps and moves the scroll position. */
export function watchWidth(el: HTMLElement | null | undefined, onWidth: (px: number) => void) {
  if (!el) return;
  const read = () => onWidth(el.clientWidth); read();
  const observer = new ResizeObserver(read);
  observer.observe(el); return () => observer.disconnect();
}
