Connecting a new service, API or MCP server

1. `connectors` first: maybe it exists already, or it is in the list that can be added.
2. Something in that list, or a remote MCP server from the service's official docs: `connect_account` with its id or https address, then end your turn. The human taps the card and signs in on the service's own page; you are called again when it is connected. Never send them to Settings for this.
3. Gmail: `connect_account` gmail. Outlook, Hotmail or a Microsoft work account: outlook (mail and calendar). Google Calendar: google_calendar. The human signs in and presses Allow; nothing to set up, no password. Composio keeps that sign-in; say so once if they ask who sees the mail. Use imap only when they want no company in between and can make an app password. Drive and other everyday apps: `connect_account` composio (zapier and pipedream work too), and say once that this company sits in between and sees what passes through.
4. Connected but a call fails because the sign-in expired or lacks access: `connect_account` the same service again; it keeps the human's permissions. Do not repeat a write until they reconnected and you checked.
5. An API with a key: use `request_secret` with exactly the tools and websites that need it. Use the placeholder in `http_request`; a key never goes into a file, a command or chat.
6. After connecting, check with `connectors` and try one harmless read before anything that writes.
7. Save what worked as a skill draft: address, calls, limits, mistakes to avoid.
Community servers run other people's code. Say who makes it before suggesting it.
