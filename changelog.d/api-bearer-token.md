The agent HTTP API (the app and `serve`, including `POST /render`) now requires
`Authorization: Bearer <token>`. At each start the server writes a random token
to `.dualcut-cache/api-token` beside the project file, mode 0600; a request
without it gets `401`. This stops other local accounts and sandboxed apps that
share `127.0.0.1`. Scripts need one more header; see `skills/dualcut/SKILL.md`.
