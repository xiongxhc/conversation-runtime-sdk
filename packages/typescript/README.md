# conversation-runtime

The TypeScript client for [Conversation Runtime](https://github.com/xiongxhc/conversation-runtime-sdk): natural
voice conversations that people can interrupt.

```bash
npm install conversation-runtime
```

This package is the client only. It holds no model, and it needs one of two programs, built from the repository:

| You want | Import | It talks to |
|---|---|---|
| Voice calls from a web page to your own assistant | `conversation-runtime/call` | The [call server](https://github.com/xiongxhc/conversation-runtime-sdk/blob/main/docs/browser-call-server.md) |
| Text and voice sessions from Node | `conversation-runtime` | The [gateway](https://github.com/xiongxhc/conversation-runtime-sdk/blob/main/README.md#quick-start) on the same machine |
| The same sessions in a browser or web view | `conversation-runtime/browser` | The gateway, through a transport you supply |

## Voice calls from a web page

`CallClient` uses the page's microphone and speaker. The page must be served over HTTPS. Your backend creates
the call and gives the page a ticket that works once.

```ts
import { CallClient } from "conversation-runtime/call";

const call = new CallClient({
  url: "wss://product.example/v1/call",
  ticket: "from your backend",
  onTranscript: (text, final) => {},
  onAnswer: (turn, delta) => {},
  onEnded: (reason) => {},
});
await call.start(); // from a click
```

If your bundler does not find the audio worklet, serve `conversation-runtime/call-worklet` yourself and pass its
address as `workletUrl`. With Vite:

```ts
import workletUrl from "conversation-runtime/call-worklet?url&no-inline";
```

[The call server guide](https://github.com/xiongxhc/conversation-runtime-sdk/blob/main/docs/browser-call-server.md) has every event and the backend's part, and
[the browser call example](https://github.com/xiongxhc/conversation-runtime-sdk/tree/main/examples/browser-call) runs on one machine.

## Connect over stdio

`StdioGatewayTransport` starts a gateway binary and talks to it over its
standard input and output. Both paths must be absolute.

```ts
import { RuntimeClient, StdioGatewayTransport } from "conversation-runtime";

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

`conversation-runtime/browser` exports the same client and types without the
stdio transport or any Node module. A browser or web view supplies its own
`RuntimeTransport`: an async iterable of decoded gateway messages, a `send` and
a `close`.

```ts
import { RuntimeClient, type RuntimeTransport } from "conversation-runtime/browser";

declare const transport: RuntimeTransport;
const client = await RuntimeClient.connect(transport);
```

## Examples

[The desktop app's transport](https://github.com/xiongxhc/conversation-runtime-sdk/blob/main/apps/desktop/src/runtime/tauri-transport.ts) is a complete browser transport,
and [the Node chat example](https://github.com/xiongxhc/conversation-runtime-sdk/tree/main/examples/node-chat) is a complete stdio client.

## License

Apache-2.0
