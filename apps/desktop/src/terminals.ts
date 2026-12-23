// Open terminals, kept outside React so they survive switching tasks and
// opening Settings. Tabs come from here; Terminal.tsx owns the xterm instances.
import { useSyncExternalStore } from "react";

export interface Term {
  key: string;
  taskId: string;
  preset: string;
  label: string;
  cwd: string;
  exited: boolean;
}

let terms: Term[] = [];
let nextKey = 0;
const listeners = new Set<() => void>();
const closers = new Map<string, () => void>();

function set(next: Term[]) {
  terms = next;
  listeners.forEach((l) => l());
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export const allTerms = () => terms;

export function useTerms(taskId: string): Term[] {
  return useSyncExternalStore(subscribe, allTerms).filter((t) => t.taskId === taskId);
}

export function addTerm(t: Omit<Term, "key" | "exited">): string {
  const key = `t${nextKey++}`;
  set([...terms, { ...t, key, exited: false }]);
  return key;
}

export function markExited(key: string) {
  set(terms.map((t) => (t.key === key ? { ...t, exited: true } : t)));
}

/** Registers what ends a terminal's program and frees its screen. */
export function onClose(key: string, close: () => void) {
  closers.set(key, close);
}

export function closeTerm(key: string) {
  closers.get(key)?.();
  closers.delete(key);
  set(terms.filter((t) => t.key !== key));
}

export function closeTermsOf(taskIds: string[]) {
  for (const t of terms.filter((t) => taskIds.includes(t.taskId))) closeTerm(t.key);
}
