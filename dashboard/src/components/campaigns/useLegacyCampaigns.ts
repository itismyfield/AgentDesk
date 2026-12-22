import { useCallback, useEffect, useRef, useState } from "react";
import { getCampaignDetail, getCampaigns, type Campaign, type CampaignLive } from "../../api/campaigns";
import { campaignRawEdges } from "./campaignGraphRouting";
import { ApiRequestError } from "../../api/httpClient";
import { groupViewScope, pruneStoredView, storedGroupViewCampaigns } from "./campaignViewStorage";

/** Never let an older read replace a revision this screen already holds, nor a summary replace the same revision in full. */
export function newest(current: Campaign[], values: Campaign[]): Campaign[] {
  return values.map((value) => {
    const previous = current.find((candidate) => candidate.id === value.id);
    if (!previous) return value;
    const keep = previous.revision > value.revision || (previous.revision === value.revision && !!value.nodes_partial && !previous.nodes_partial);
    return keep ? previous : value;
  });
}

export interface DetailError { id: string; message: string; notFound: boolean }

/** Ledger campaigns: the whole list on mount, on refresh and on the panel's slower list beat; the shown campaign on each poll. */
export function useLegacyCampaigns() {
  const [campaigns, setCampaigns] = useState<Campaign[]>([]);
  const [live, setLive] = useState<CampaignLive>({});
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [detailError, setDetailError] = useState<DetailError | null>(null);
  const [refreshedAt, setRefreshedAt] = useState<number | null>(null);
  const mounted = useRef(true);
  const listRequest = useRef(0);
  const detailRequest = useRef(0);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; listRequest.current++; detailRequest.current++; };
  }, []);

  // Saved tie layouts follow every loaded definition, even while no graph is open, a campaign has no tasks or
  // the campaign is gone (an id created again must not bring old ties back). Only after a successful load.
  useEffect(() => {
    if (refreshedAt === null) return;
    const loaded = new Map(campaigns.map((value) => [value.id, value]));
    for (const id of new Set([...loaded.keys(), ...storedGroupViewCampaigns()])) {
      const shown = loaded.get(id);
      pruneStoredView(groupViewScope(id), shown ? campaignRawEdges(shown.nodes) : [], shown?.revision ?? null);
    }
  }, [campaigns, refreshedAt]);

  /** `quiet` reads in the background without putting the panel into its loading state. */
  const refresh = useCallback(async (quiet = false) => {
    const id = ++listRequest.current;
    if (!quiet) setLoading(true);
    try {
      const { campaigns: values, live: nextLive } = await getCampaigns();
      if (!mounted.current || id !== listRequest.current) return;
      setLive(nextLive);
      setCampaigns((current) => newest(current, values));
      setError(null); setRefreshedAt(Date.now());
    } catch (cause) {
      if (mounted.current && id === listRequest.current) setError(cause instanceof Error ? cause.message : "Unable to load projects");
    } finally { if (mounted.current && id === listRequest.current) setLoading(false); }
  }, []);

  const refreshCampaign = useCallback(async (campaignId: string) => {
    const id = ++detailRequest.current;
    try {
      const { campaign, live: nodeLive } = await getCampaignDetail(campaignId);
      if (!mounted.current || id !== detailRequest.current) return;
      setLive((current) => ({ ...current, [campaignId]: nodeLive }));
      setCampaigns((current) => current.some((value) => value.id === campaignId)
        ? current.map((value) => value.id === campaignId ? newest([value], [campaign])[0] : value)
        : [...current, campaign]);
      setDetailError(null);
    } catch (cause) {
      if (!mounted.current || id !== detailRequest.current) return;
      setDetailError({
        id: campaignId,
        message: cause instanceof Error ? cause.message : "Unable to load the project",
        notFound: cause instanceof ApiRequestError && cause.status === 404,
      });
    }
  }, []);

  const onSaved = useCallback((updated: Campaign) => {
    // A read started before this save must not replace its result.
    listRequest.current++; detailRequest.current++;
    setLoading(false); setDetailError(null);
    setCampaigns((current) => current.map((value) => value.id === updated.id && updated.revision >= value.revision ? updated : value));
  }, []);

  const forget = useCallback((campaignId: string) => {
    setCampaigns((current) => current.filter((value) => value.id !== campaignId));
  }, []);

  const onDeleted = useCallback((campaignId: string) => {
    listRequest.current++; detailRequest.current++;
    setLoading(false); setDetailError(null);
    setLive((current) => {
      if (!(campaignId in current)) return current;
      const rest = { ...current };
      delete rest[campaignId];
      return rest;
    });
    setCampaigns((current) => current.filter((value) => value.id !== campaignId));
  }, []);

  return { campaigns, live, loading, error, detailError, refreshedAt, refresh, refreshCampaign, forget, onSaved, onDeleted };
}
