[ADK API Usage]
Before ADK API work, inspect `GET /api/docs`, then `/api/docs/{group}/{category}`; docs override guessed CLI/source patterns. If missing or wrong, do not query the DB directly; emit one standalone `API_FRICTION: {...}` final-response line (endpoint, friction_type, summary, workaround, suggested_fix); runtime strips it.
