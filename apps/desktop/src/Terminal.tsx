import { useEffect, useRef } from "react";
import { Terminal as XTerm } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { api } from "./api";
import { markExited, onClose, Term } from "./terminals";

interface Screen {
  el: HTMLDivElement;
  xterm: XTerm;
  fit: () => void;
}

const screens = new Map<string, Screen>();

/** Starts the terminal's program in its own detached element. */
function createScreen(t: Term, host: HTMLElement): Screen {
  const el = document.createElement("div");
  el.style.height = "100%";
  host.appendChild(el); // xterm measures its font on open
  const xterm = new XTerm({
    cursorBlink: true,
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
    fontSize: 13,
    scrollback: 5000,
    theme: { background: "#0b0d12", foreground: "#d7dae0" },
  });
  const addon = new FitAddon();
  xterm.loadAddon(addon);
  xterm.open(el);
  addon.fit();

  let id: number | null = null;
  let closed = false;
  api
    .openTerminal(t.cwd, t.preset, xterm.cols, xterm.rows, (out) => {
      if (closed) return;
      if (out.kind === "data") xterm.write(out.data);
      else {
        xterm.write(`\r\n\x1b[2m[process exited${out.code != null ? ` with code ${out.code}` : ""}]\x1b[0m\r\n`);
        id = null;
        markExited(t.key);
      }
    })
    .then((tid) => {
      if (closed) api.closeTerminal(tid).catch(() => {});
      else id = tid;
    })
    .catch((e) => {
      if (closed) return;
      xterm.write(`\x1b[31m${String(e)}\x1b[0m\r\n`);
      markExited(t.key);
    });
  xterm.onData((d) => {
    if (id != null) api.writeTerminal(id, d).catch(() => {});
  });
  xterm.onResize(({ cols, rows }) => {
    if (id != null) api.resizeTerminal(id, cols, rows).catch(() => {});
  });

  onClose(t.key, () => {
    closed = true;
    if (id != null) api.closeTerminal(id).catch(() => {});
    xterm.dispose();
    el.remove();
    screens.delete(t.key);
  });
  return { el, xterm, fit: () => addon.fit() };
}

/**
 * Shows a raw terminal (PTY) running a shell or an agent CLI. Unmanaged:
 * Omni-Code only passes keystrokes and output through. The program keeps
 * running while the pane is not shown, until `closeTerm`.
 */
export function TerminalPane({ term }: { term: Term }) {
  const host = useRef<HTMLDivElement>(null);
  const { key } = term;

  useEffect(() => {
    const el = host.current;
    if (!el) return;
    let screen = screens.get(key);
    if (screen) el.appendChild(screen.el);
    else screens.set(key, (screen = createScreen(term, el)));
    const { xterm, fit, el: view } = screen;

    const resize = new ResizeObserver(() => {
      if (el.clientWidth > 0) fit();
    });
    resize.observe(el);
    xterm.focus();
    return () => {
      resize.disconnect();
      view.remove();
    };
    // `term` changes identity when it exits; the screen depends only on its key.
  }, [key]);

  return <div className="terminal" ref={host} />;
}
