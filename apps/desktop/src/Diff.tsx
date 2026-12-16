export function Diff({ text, limit = 20000 }: { text: string; limit?: number }) {
  return (
    <pre className="tool-io diff">
      {clip(text, limit)
        .split("\n")
        .map((line, i) => (
          <div
            key={i}
            className={
              line.startsWith("+") && !line.startsWith("+++")
                ? "add"
                : line.startsWith("-") && !line.startsWith("---")
                  ? "del"
                  : line.startsWith("@@")
                    ? "hunk"
                    : undefined
            }
          >
            {line || " "}
          </div>
        ))}
    </pre>
  );
}

const clip = (s: string, max = 20000) => (s.length > max ? s.slice(0, max) + `\n… (${s.length - max} more chars)` : s);
