# Discord cards

Agents can post cards in a conversation instead of plain text. A card can hold
buttons, a menu, a chart, a table, and sections that fold.

## What you can do

- Press a button or choose from a menu, and the agent gets your answer.
- Read numbers as a bar, line, area, scatter, or pie chart.
- Follow work one agent hands to another on a card that updates as it moves
  along.

## Ask for a card

In an agent's channel, say what you want to see and point the agent to the card
guide. For example:

> Run `agentdesk guide cards`, then post a card here with a line chart of Mon 2,
> Tue 4, Wed 7 and a button labelled Full list.

## Send one yourself

Save this as `card.json`:

```json
{"version": "1.0", "createSurface": {"surfaceId": "weekly",
 "catalogId": "https://openui.com/catalogs/channels",
 "dataModel": {"selected": []}, "components": [
  {"component": "Card", "id": "root", "children": ["title", "trend", "pick", "send"]},
  {"component": "Header", "id": "title", "text": "Weekly report"},
  {"component": "Chart", "id": "trend", "kind": "line", "title": "Tasks finished",
   "labels": ["Mon", "Tue", "Wed"], "series": [{"name": "Done", "values": [2, 4, 7]}]},
  {"component": "Select", "id": "pick", "label": "Pick a format",
   "submitOnSelect": false, "value": {"@path": "/selected"},
   "options": [{"label": "Table", "value": "table"}, {"label": "Summary", "value": "summary"}]},
  {"component": "Button", "id": "send", "child": "sendLabel",
   "action": {"event": {"name": "send"}}},
  {"component": "Text", "id": "sendLabel", "text": "Send"}]}}
```

Then post it from the computer that runs AgentDesk:

```sh
agentdesk discord-sendcard --channel <channel-id> --file card.json
```

The channel must belong to an agent. A thread in that channel works too.

Buttons and menus work for 24 hours. By default a card closes after its first
answer reaches the agent. Run `agentdesk guide cards` for every part a card can
use.
