[ADK API Usage]
Before ADK API work, inspect `GET /api/docs`, then `/api/docs/{group}/{category}`. The docs override guessed CLI/source patterns. Never query the DB directly.
Report missing or wrong docs with `agentdesk api POST /api/friction '{"endpoint":"GET /api/agents","friction_type":"missing-docs","summary":"Missing response fields"}'` Optional `workaround`, `suggested_fix`. Omit private data.
