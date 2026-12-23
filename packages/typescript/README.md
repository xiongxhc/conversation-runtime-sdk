# @conversation/runtime

The TypeScript client for the Conversation Runtime gateway. It starts text and
voice turns, streams their events, interrupts them, and reaches the runtime's
persona, memory and recording controls. The runtime itself is a separate Rust
process and this package holds no model. Only the browser call client handles
audio.

## Connect over stdio

`StdioGatewayTransport` starts a gateway binary and talks to it over its
standard input and output. Both paths must be absolute.

```ts
import { RuntimeClient, StdioGatewayTransport } from "@conversation/runtime";

const transport = await StdioGatewayTransport.start({
  gatewayPath: "/absolute/path/to/conversation-runtime-gateway",
  configPath: "/absolute/path/to/gateway.toml",
});
const client = await RuntimeClient.connect(transport);
try {
  const turn = await client.startTurn("Hello");
  for await (const event of turn.events) {
    if (event.type === "text_delta") process.stdout.write(event.delta);
  }
} finally {
  await client.close();
}
```

`client.close()` also stops the gateway. A request the gateway refuses rejects
with `CommandRejectedError` and leaves the connection open. Input the gateway
could not read, such as text cut in the middle of an emoji, is refused with
`ProtocolError` before anything is sent.

## Browser entry

`@conversation/runtime/browser` exports the same client and types without the
stdio transport or any Node module. A browser or web view supplies its own
`RuntimeTransport`: an async iterable of decoded gateway messages, a `send` and
a `close`.

```ts
import { RuntimeClient, type RuntimeTransport } from "@conversation/runtime/browser";

declare const transport: RuntimeTransport;
const client = await RuntimeClient.connect(transport);
```

## Browser call entry

`@conversation/runtime/call` exports `CallClient`, a voice call from a web page
to `conversation-call-server`. It uses the page's microphone and speaker. See
`docs/browser-call-server.md` in the repository, and `examples/browser-call`.

```ts
import { CallClient } from "@conversation/runtime/call";

const call = new CallClient({ url: "wss://product.example/v1/call", ticket: "from your backend" });
await call.start(); // from a click
```

If your bundler does not find the audio worklet, serve
`@conversation/runtime/call-worklet` yourself and pass its address as
`workletUrl`.

## Examples

The desktop app's transport in `apps/desktop/src/runtime/tauri-transport.ts` is
a complete example, and `examples/node-chat` is a complete stdio client.
