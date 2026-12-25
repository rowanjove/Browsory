export function historyRowTarget(
  key: string, index: number, count: number, viewportHeight: number, rowHeight: number,
): number | null {
  if (!count) return null;
  const page = Math.max(1, Math.floor(viewportHeight / rowHeight));
  switch (key) {
    case 'ArrowDown': return Math.min(count - 1, index + 1);
    case 'ArrowUp': return Math.max(0, index - 1);
    case 'PageDown': return Math.min(count - 1, index + page);
    case 'PageUp': return Math.max(0, index - page);
    default: return null;
  }
}
