import { useEffect, useRef } from "react";
import { Terminal as XTerm } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { api } from "./api";

/**
 * A raw terminal (PTY) running a shell or an agent CLI in `cwd`. Unmanaged:
 * Omni-Code only passes keystrokes and output through. The program is killed
 * when the pane unmounts.
 */
export function TerminalPane(props: { cwd: string; preset: string; onExit?: (code: number | null) => void }) {
  const { cwd, preset } = props;
  const host = useRef<HTMLDivElement>(null);
  const onExit = useRef(props.onExit);
  onExit.current = props.onExit;

  useEffect(() => {
    const el = host.current;
    if (!el) return;
    const term = new XTerm({
      cursorBlink: true,
      fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
      fontSize: 13,
      scrollback: 5000,
      theme: { background: "#0b0d12", foreground: "#d7dae0" },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el);
    fit.fit();

    let id: number | null = null;
    let disposed = false;
    api
      .openTerminal(cwd, preset, term.cols, term.rows, (out) => {
        if (out.kind === "data") term.write(out.data);
        else {
          term.write(`\r\n\x1b[2m[process exited${out.code != null ? ` with code ${out.code}` : ""}]\x1b[0m\r\n`);
          id = null;
          onExit.current?.(out.code);
        }
      })
      .then((tid) => {
        if (disposed) api.closeTerminal(tid).catch(() => {});
        else id = tid;
      })
      .catch((e) => term.write(`\x1b[31m${String(e)}\x1b[0m\r\n`));

    const input = term.onData((d) => {
      if (id != null) api.writeTerminal(id, d).catch(() => {});
    });
    const resize = new ResizeObserver(() => {
      fit.fit();
      if (id != null) api.resizeTerminal(id, term.cols, term.rows).catch(() => {});
    });
    resize.observe(el);
    term.focus();

    return () => {
      disposed = true;
      resize.disconnect();
      input.dispose();
      if (id != null) api.closeTerminal(id).catch(() => {});
      term.dispose();
    };
  }, [cwd, preset]);

  return <div className="terminal" ref={host} />;
}
