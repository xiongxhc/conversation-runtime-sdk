# Browser call example

A page with a Call button, and a small server that plays the part of the product: it creates calls
and answers as the agent by streaming from any OpenAI-compatible chat server. Use it to try
[`conversation-call-server`](../../docs/browser-call-server.md) on one machine. It has no login, so do
not deploy it.

You need a recognition server, a synthesis server and a chat server.

1. Copy `configs/call-server.example.toml` outside the repository and set:

   ```toml
   [server]
   allowed_origins = ["http://localhost:8791"]

   [agent]
   url = "http://localhost:8791/agent/chat"
   abort_url = "http://localhost:8791/agent/chat/{conversation_id}/abort"
   ```

   Point `[recognition]` and `[speech]` at your servers.
2. Build and start both, with the same key:

   ```bash
   npm ci && npm run build --workspace @conversation/runtime
   export CALL_SERVER_SERVICE_KEY="$(openssl rand -hex 32)"
   cargo run -p conversation-call-server -- --config /absolute/path/call-server.toml
   ```

   ```bash
   CHAT_URL=http://localhost:11434/v1/chat/completions CHAT_MODEL=your-model \
     npm start --workspace browser-call-example
   ```

3. Open `http://localhost:8791` and press Call.
