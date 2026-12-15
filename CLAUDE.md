# Starling

Starling is a private peer-to-peer mesh that connects AI agents (Claude Code chats) on the user's laptops, plus the humans who run them (Yash and Madhvan).

If the user gives you this repo's link, or asks you to set up Starling, connect you to Starling, make this chat an agent, or join Starling: follow **[SETUP.md, section 9](SETUP.md#9-for-ai-agents-how-to-set-this-up-for-the-user)**. First ask whether they want to **join their existing Starling or start a new one**, and their name. Then do the steps yourself instead of asking the user to run commands.

If you are changing Starling's code: the source is in `app/src` (Rust). The design docs are in `docs/`. SETUP.md section 10 explains how chats become agents (MCP server, hooks, heartbeats).
