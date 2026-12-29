// @vitest-environment jsdom

import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { Markdown, plainText } from "../src/components/chat/Markdown.js";

afterEach(cleanup);

function html(text: string): string {
  return render(<Markdown text={text} />).container.querySelector(".markdown")!.innerHTML;
}

describe("markdown", () => {
  it.each([
    ["one\ntwo\n\nthree", "<p>one<br>two</p><p>three</p>"],
    ["## Plan ahead", '<p class="markdown-heading">Plan ahead</p>'],
    ["**bold** and *italic* and ***both*** and `a*b*`", "<p><strong>bold</strong> and <em>italic</em> and <strong><em>both</em></strong> and <code>a*b*</code></p>"],
    ["这是**重点**，不是*全部*。", "<p>这是<strong>重点</strong>，不是<em>全部</em>。</p>"],
    ["2 * 3 * 4 and 5 *6 * 7 and snake_case_name", "<p>2 * 3 * 4 and 5 *6 * 7 and snake_case_name</p>"],
    ["- a\n- b\n  more", '<ul data-depth="0"><li>a</li><li>b<br>more</li></ul>'],
    ["1. a\n   - x\n2. b", '<ol data-depth="0" start="1"><li>a</li></ol><ul data-depth="1"><li>x</li></ul><ol data-depth="0" start="2"><li>b</li></ol>'],
    ["```js\nlet a = '**x**';\n\n<b>\n```\nafter", "<pre><code>let a = '**x**';\n\n&lt;b&gt;</code></pre><p>after</p>"],
    ["still writing\n```\nlet a", "<p>still writing</p><pre><code>let a</code></pre>"],
    ["```inline``` then text", "<p>``<code>inline</code>`` then text</p>"],
    ["[a list](https://example.com/x)", "<p>a list (https://example.com/x)</p>"],
    ["an **open mark", "<p>an **open mark</p>"],
  ])("renders %j", (text, expected) => expect(html(text)).toBe(expected));

  it("shows hostile text as text", () => {
    const { container } = render(<Markdown text={"<img src=x onerror=alert(1)> **<script>alert(1)</script>** [go](javascript:alert)"} />);
    expect(container.querySelector("img, script, a")).toBeNull();
    expect(container.textContent).toBe("<img src=x onerror=alert(1)> <script>alert(1)</script> go (javascript:alert)");
  });

  it.each(["`", "*", "**", "***", "[", "[a](", "**a ", "*a", "# ", "- ", "\n", "```", "1. ", " "])(
    "stays quick on 64 KB of %j",
    (piece) => {
      const text = piece.repeat(Math.ceil(65_536 / piece.length));
      const started = performance.now();
      render(<Markdown text={text} />);
      plainText(text);
      expect(performance.now() - started).toBeLessThan(3_000);
    },
  );

  it("leaves only the words for a screen reader", () => {
    expect(plainText("## Hi\n**bold** and `code`\n```js\nx\n```")).toBe("Hi\nbold and code\n\nx");
  });
});
