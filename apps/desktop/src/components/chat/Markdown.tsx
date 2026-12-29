import { Fragment, memo, type ReactNode } from "react";

type Block =
  | { kind: "code"; text: string }
  | { kind: "heading"; text: string }
  | { kind: "list"; depth: number; items: string[][]; ordered: boolean; start: number }
  | { kind: "paragraph"; lines: string[] };

/**
 * The part of markdown that models write, as React elements. Nothing is parsed as HTML, a link is
 * only text, and every pattern below is linear, so a strange reply can neither run script, open a
 * page nor freeze the window.
 */
export const Markdown = memo(function Markdown({ text }: { text: string }) {
  return <div className="markdown">{blocksOf(text).map(renderBlock)}</div>;
});

/** The words alone, for a screen reader. */
export function plainText(text: string): string {
  return text.replace(/^[ \t]*(?:```|~~~).*$/gm, "").replace(/[*`#]/g, "").trim();
}

function renderBlock(block: Block, index: number): ReactNode {
  switch (block.kind) {
    case "code":
      return <pre key={index}><code>{block.text}</code></pre>;
    case "heading":
      return <p className="markdown-heading" key={index}>{inline(block.text)}</p>;
    case "paragraph":
      return <p key={index}>{lines(block.lines)}</p>;
    case "list": {
      const items = block.items.map((item, position) => <li key={position}>{lines(item)}</li>);
      return block.ordered
        ? <ol data-depth={block.depth} key={index} start={block.start}>{items}</ol>
        : <ul data-depth={block.depth} key={index}>{items}</ul>;
    }
  }
}

function lines(values: readonly string[]): ReactNode {
  return values.map((value, index) => (
    <Fragment key={index}>
      {index > 0 ? <br /> : null}
      {inline(value)}
    </Fragment>
  ));
}

function blocksOf(text: string): Block[] {
  const blocks: Block[] = [];
  const source = text.split(/\r\n|\r|\n/);
  // The block the next line may still belong to.
  let open: Block | undefined;
  const add = (block: Block) => {
    blocks.push(block);
    open = block;
  };
  for (let index = 0; index < source.length; index += 1) {
    const line = source[index]!;
    const fence = /^\s*(```|~~~)[^`]*$/.exec(line)?.[1];
    if (fence) {
      const code: string[] = [];
      // A fence that is never closed is a reply still being written: the rest is code.
      while (index + 1 < source.length && !source[index + 1]!.trimStart().startsWith(fence)) {
        index += 1;
        code.push(source[index]!);
      }
      index += 1;
      add({ kind: "code", text: code.join("\n") });
      open = undefined;
      continue;
    }
    if (line.trim() === "") {
      open = undefined;
      continue;
    }
    const heading = /^#{1,6}\s+(\S.*)$/.exec(line)?.[1];
    if (heading) {
      add({ kind: "heading", text: heading });
      open = undefined;
      continue;
    }
    const item = /^(\s*)([-*•]|\d{1,3}[.)])\s+(\S.*)$/.exec(line);
    if (item) {
      const indent = item[1]!.replaceAll("\t", "    ").length;
      const depth = indent === 0 ? 0 : indent <= 4 ? 1 : 2;
      const ordered = /\d/.test(item[2]!);
      if (open?.kind === "list" && open.ordered === ordered && open.depth === depth) {
        open.items.push([item[3]!]);
      } else {
        add({ kind: "list", depth, items: [[item[3]!]], ordered, start: ordered ? Number.parseInt(item[2]!, 10) : 1 });
      }
      continue;
    }
    if (open?.kind === "list" && /^\s/.test(line)) {
      open.items.at(-1)!.push(line.trim());
    } else if (open?.kind === "paragraph") {
      open.lines.push(line);
    } else {
      add({ kind: "paragraph", lines: [line] });
    }
  }
  return blocks;
}

const marks =
  /`([^`\n]+)`|\*\*\*([^*\s][^*\n]*)\*\*\*|\*\*([^*\s][^*\n]*)\*\*|\*([^*\s][^*\n]*)\*|\[([^[\]\n]+)\]\(([^()\s]+)\)/g;

function inline(text: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  let from = 0;
  for (const match of text.matchAll(marks)) {
    const [whole, code, both, bold, italic, label, address] = match;
    const styled = both ?? bold ?? italic;
    // "2 *3 * 4" is arithmetic, not emphasis.
    if (styled !== undefined && styled.trimEnd() !== styled) continue;
    const key = match.index;
    nodes.push(text.slice(from, key));
    from = key + whole.length;
    if (code !== undefined) nodes.push(<code key={key}>{code}</code>);
    else if (both !== undefined) nodes.push(<strong key={key}><em>{inline(both)}</em></strong>);
    else if (bold !== undefined) nodes.push(<strong key={key}>{inline(bold)}</strong>);
    else if (italic !== undefined) nodes.push(<em key={key}>{inline(italic)}</em>);
    else nodes.push(label === address ? address! : `${label} (${address})`);
  }
  nodes.push(text.slice(from));
  return nodes;
}
