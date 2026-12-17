/** Everything outside `dialog` (siblings of it and of each ancestor) cannot be reached while it is open. */
export function makeOutsideInert(dialog: HTMLElement): () => void {
  const changed: Array<[HTMLElement, boolean]> = [];
  for (let node: HTMLElement | null = dialog; node?.parentElement; node = node.parentElement) {
    for (const sibling of [...node.parentElement.children] as HTMLElement[]) {
      if (sibling === node) continue;
      changed.push([sibling, sibling.inert]);
      sibling.inert = true;
    }
  }
  return () => changed.forEach(([element, previous]) => { element.inert = previous; });
}

export const FOCUSABLE = 'button:not([disabled]), select:not([disabled]), textarea:not([disabled]), input:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])';
