const listeners = new Set<() => void>()

/** Closes every toast. A toast that work started before this asks for later does not show. */
export function clearToasts(): void {
  listeners.forEach((l) => l())
}

/** Runs `listener` on each `clearToasts`. Returns how to stop. */
export function onClearToasts(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}
