import { describe, expect, it } from "vitest";

import { buildDiscordChannelLinks, describeDispatchedSession } from "./discord-routing";

describe("discord-routing", () => {
  it("builds Discord web and app links", () => {
    expect(buildDiscordChannelLinks("9000000000000084711", "9000000000000084712")).toEqual({
      webUrl: "https://discord.com/channels/9000000000000084712/9000000000000084711",
      deepLink: "discord://discord.com/channels/9000000000000084712/9000000000000084711",
    });
  });

  it("does not build Discord links from placeholder ids", () => {
    expect(buildDiscordChannelLinks("9000000000000084711", "123")).toEqual({
      webUrl: null,
      deepLink: null,
    });
  });

  it("prefers canonical deeplink_url + thread_deeplink_url over legacy aliases", () => {
    const summary = describeDispatchedSession({
      thread_channel_id: "456",
      channel_id: "9000000000000084711",
      thread_id: "9000000000000084711",
      session_key: "host:AgentDesk-claude-channel-x",
      name: null,
      guild_id: "9000000000000084712",
      deeplink_url: "https://discord.com/channels/9000000000000084712/9000000000000084711",
      thread_deeplink_url: "discord://discord.com/channels/9000000000000084712/9000000000000084711",
      channel_web_url: "https://discord.com/channels/9000000000000084712/1484972949429000000",
      channel_deeplink_url: "discord://discord.com/channels/9000000000000084712/1484972949429000000",
    } as any);

    expect(summary.webUrl).toBe("https://discord.com/channels/9000000000000084712/9000000000000084711");
    expect(summary.deepLink).toBe("discord://discord.com/channels/9000000000000084712/9000000000000084711");
  });

  it("falls back to legacy channel_web_url / channel_deeplink_url when canonical fields are absent", () => {
    const summary = describeDispatchedSession({
      thread_channel_id: "9000000000000084711",
      session_key: "host:AgentDesk-claude-channel-x",
      name: null,
      guild_id: "9000000000000084712",
      channel_web_url: "https://discord.com/channels/9000000000000084712/9000000000000084711",
      channel_deeplink_url: "discord://discord.com/channels/9000000000000084712/9000000000000084711",
    } as any);

    expect(summary.webUrl).toBe("https://discord.com/channels/9000000000000084712/9000000000000084711");
    expect(summary.deepLink).toBe("discord://discord.com/channels/9000000000000084712/9000000000000084711");
  });

  it("ignores invalid canonical dispatched-session URLs before fallback", () => {
    const summary = describeDispatchedSession({
      thread_channel_id: "9000000000000084711",
      session_key: "host:AgentDesk-claude-channel-x",
      name: null,
      guild_id: "9000000000000084712",
      deeplink_url: "https://discord.com/channels/123/9000000000000084711",
      thread_deeplink_url: "discord://discord.com/channels/123/9000000000000084711",
    } as any);

    expect(summary.webUrl).toBe("https://discord.com/channels/9000000000000084712/9000000000000084711");
    expect(summary.deepLink).toBe("discord://discord.com/channels/9000000000000084712/9000000000000084711");
  });
});
