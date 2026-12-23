import { expect, test, vi } from "vitest";
import { addTerm, allTerms, closeTerm, closeTermsOf, markExited, onClose } from "./terminals";

const term = (taskId: string) => addTerm({ taskId, preset: "shell", label: "Shell", cwd: "/p" });

test("terminals stay open until closed, per task", () => {
  const a = term("a");
  const b = term("b");
  const closeA = vi.fn();
  const closeB = vi.fn();
  onClose(a, closeA);
  onClose(b, closeB);
  expect(a).not.toBe(b);

  markExited(a);
  expect(allTerms().map((t) => t.exited)).toEqual([true, false]);

  closeTermsOf(["b"]);
  expect(closeB).toHaveBeenCalledOnce();
  expect(allTerms().map((t) => t.key)).toEqual([a]);

  closeTerm(a);
  closeTerm(a);
  expect(closeA).toHaveBeenCalledOnce();
  expect(allTerms()).toEqual([]);
});
