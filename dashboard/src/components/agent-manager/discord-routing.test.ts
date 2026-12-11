import { describe, expect, it } from "vitest";

import {
  buildDiscordChannelLinks,
  buildDiscordThreadLinks,
  describeDiscordTarget,
  describeDispatchedSession,
  formatDiscordSummary,
} from "./discord-routing";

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

  it("formats a resolved thread with parent channel context", () => {
    const summary = describeDiscordTarget(
      "9000000000000084711",
      {
        id: "9000000000000084711",
        guild_id: "9000000000000084712",
        name: "리뷰 스레드",
        parent_id: "1485506232256168000",
      },
      {
        id: "1485506232256168000",
        guild_id: "9000000000000084712",
        name: "adk-cdx",
      },
    );

    expect(summary.title).toBe("리뷰 스레드");
    expect(summary.subtitle).toBe("#adk-cdx");
    expect(summary.deepLink).toBe("discord://discord.com/channels/9000000000000084712/9000000000000084711");
  });

  it("builds Discord thread web and app links from auto-queue thread URLs", () => {
    expect(
      buildDiscordThreadLinks({
        url: "https://discord.com/channels/9000000000000084712/9000000000000084711",
      }),
    ).toEqual({
      webUrl: "https://discord.com/channels/9000000000000084712/9000000000000084711",
      deepLink: "discord://discord.com/channels/9000000000000084712/9000000000000084711",
    });
  });

  it("does not deeplink auto-queue thread URLs with placeholder guild ids", () => {
    expect(
      buildDiscordThreadLinks({
        url: "https://discord.com/channels/123/9000000000000084711",
      }),
    ).toEqual({
      webUrl: null,
      deepLink: null,
    });
  });

  it("uses parsed channel names as session fallback text", () => {
    const summary = describeDispatchedSession({
      thread_channel_id: null,
      session_key: "host:AgentDesk-claude-agentdesk-cc",
      name: null,
    } as any);

    expect(formatDiscordSummary(summary)).toBe("#agentdesk-cc");
    expect(summary.webUrl).toBeNull();
  });

  /* Issue #1241: the dashboard must consume the canonical deeplink_url +
     thread_deeplink_url fields the backend now ships and paste them straight
     into anchor `href`s, without rebuilding URLs client-side. */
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
      // Legacy fields intentionally point at a different (stale) URL pair so
      // we can prove the canonical fields win.
      channel_web_url: "https://discord.com/channels/9000000000000084712/1485506232256168999",
      channel_deeplink_url: "discord://discord.com/channels/9000000000000084712/1485506232256168999",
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
