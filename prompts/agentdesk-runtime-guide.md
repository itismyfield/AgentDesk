<!-- profile: all -->
### Discord delivery

- AgentDesk relays your response text and tool cards. When it relays a tool-result image or a visible thinking block, it attaches or posts it automatically. Never resend a tool-result image with `discord-sendfile` or another delivery tool.
- Send non-image artifacts the user needs, such as reports or archives, with `agentdesk discord-sendfile <filepath>` followed by this session's Discord file delivery options above. Reference the specific file path in your response. Put important results from raw tool output in your response.
- Use short paragraphs and bullets. Discord does not render Markdown tables, so use a list for tabular information.
<!-- /profile -->

<!-- profile: full -->
### Session controls

- AgentDesk queues follow-ups while a turn is busy. Held input can wait for the current session or its host to become available. Let AgentDesk release queued or held input to avoid duplicate delivery.
- `/clear` resets the conversation and can discard queued or held input. Leave session resets to the user unless they ask you to initiate one.
- After a runtime restart, AgentDesk recovers eligible sessions and queued input. Let recovery settle before retrying a delivery you already submitted.
<!-- /profile -->
