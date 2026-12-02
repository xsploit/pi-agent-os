# Connector research and plan (2026-12-02)

Method: unauthenticated discovery probe of 41 public MCP endpoints, plus official docs. Nothing was registered or signed in to:
"advertises" means the OAuth metadata has a registration endpoint, not that a custom client was accepted.

## Routes, best first
1. **Self-registering MCP sign-in** (OAuth + PKCE + dynamic registration). Advertised by: Airtable, Atlassian, Canva, ClickUp, Cloudflare,
   Context7, Dropbox, Exa, Figma, Granola, Hugging Face, Intercom, Linear, Monday, Neon, Notion, PayPal, Plaid, Readwise, Runway, Sentry,
   Square, Stripe, Supabase, Todoist, Vercel, Webflow, Wix, Zapier, vidIQ.
   - Figma reportedly rejects clients by name (community reports). Do not impersonate an approved client.
   - Vercel documents CIMD (a hosted client metadata document) or prior review; its advertised registration may not be enough.
   - Zapier's install page points unlisted clients to a connection token made at mcp.zapier.com.
2. **Google** (Gmail, Calendar, Drive, ...): official MCP servers. The guide has a "Quick setup for personal use": the user creates a Google Cloud
   project and an OAuth client that works only for their own account. Personal-mode apps need no verification and show no "unverified app" screen;
   the mode is one-way. External "Testing" projects get 7-day refresh tokens, so do not use Testing. Not confirmed: personal-mode token lifetime,
   whether any MCP client is accepted, whether Gmail can send (docs name search, read, draft).
3. **Email by IMAP/SMTP app password**: Gmail still offers them (2-Step Verification required, Google discourages them; not for work/school or
   Advanced Protection accounts). iCloud per Muse's connector docs. Not Outlook.com.
4. **Microsoft**: device code sign-in supports personal accounts (`/consumers`). Needs an app registration.
5. **Token**: GitHub, Slack. Slack MCP takes Marketplace or internal apps only and has no dynamic registration.
6. **Hub** (Composio): free tier with managed OAuth, its own pages disagree on limits (10k vs 100k calls/month). Tokens live with them, so opt-in only.
7. **Agent's browser**: Messenger, Marketplace and anything without an API. Last, after the CDP/profile secret exposure is fixed.

## Build order
1. Generic MCP client in the broker: discovery, registration, PKCE, refresh, tokens in Sentinel; every remote tool starts as `ask`; results fenced.
   Remote tool descriptions are untrusted; a changed tool definition drops its saved permission.
2. Google personal setup on top of it, then IMAP/SMTP fallback.
3. Background sub-agents: spawn returns at once, the chat stays free, the result arrives as a handoff (data, never authorization); depth cap 2.
4. Microsoft device code; hub as an option; browser-only services.
