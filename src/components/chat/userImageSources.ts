import { useEffect, useMemo, useState } from "react";
import { readHistoryImage } from "../../lib/ipc";
import type { TranscriptImage } from "../../lib/types";

export type UserImageSource = { src: string | null; failed: boolean };

export type LoadedImage = { data: string | null };

/** In-flight reads only; loaded bytes live in the mounted row's state. */
const pendingBytes = new Map<string, Promise<string>>();

export function loadHistoryImageBytes(attachmentId: string): Promise<string> {
  const pending = pendingBytes.get(attachmentId);
  if (pending) return pending;
  const request = readHistoryImage(attachmentId);
  pendingBytes.set(attachmentId, request);
  void request.then(
    () => {
      if (pendingBytes.get(attachmentId) === request) pendingBytes.delete(attachmentId);
    },
    () => {
      if (pendingBytes.get(attachmentId) === request) pendingBytes.delete(attachmentId);
    },
  );
  return request;
}

/**
 * Loads file-backed images once the row is visible (or on mount without
 * IntersectionObserver). Inline bytes win and legacy images never hit IPC.
 */
export function useUserImageSources(images: TranscriptImage[]): {
  sources: Record<string, LoadedImage>;
  hostRef: ((element: HTMLElement | null) => void) | undefined;
} {
  const [host, setHost] = useState<HTMLElement | null>(null);
  const [sources, setSources] = useState<Record<string, LoadedImage>>({});
  const requests = useMemo(() => {
    const ids = new Set<string>();
    for (const image of images) {
      if (image.attachmentId && !image.data) ids.add(image.attachmentId);
    }
    return [...ids];
  }, [images]);

  useEffect(() => {
    if (requests.length === 0) return;
    let cancelled = false;
    const load = () => {
      for (const id of requests) {
        loadHistoryImageBytes(id)
          .then((data) => {
            if (cancelled) return;
            setSources((previous) => ({ ...previous, [id]: { data } }));
          })
          .catch(() => {
            if (cancelled) return;
            setSources((previous) => ({ ...previous, [id]: { data: null } }));
          });
      }
    };
    if (typeof IntersectionObserver === "undefined") {
      load();
      return () => {
        cancelled = true;
      };
    }
    // Wait for the row ref before observing; the effect reruns once it lands.
    if (!host) return;
    const observer = new IntersectionObserver((entries) => {
      if (cancelled || !entries.some((entry) => entry.isIntersecting)) return;
      observer.disconnect();
      load();
    });
    observer.observe(host);
    return () => {
      cancelled = true;
      observer.disconnect();
    };
  }, [host, requests]);

  // Text-only/inline-only rows never mount a ref, so no host state is stored.
  return { sources, hostRef: requests.length > 0 ? setHost : undefined };
}

/** Inline data wins; a file-backed image waits for its lazy load. */
export function userImageSource(
  image: TranscriptImage,
  sources: Record<string, LoadedImage>,
): UserImageSource | undefined {
  if (image.data) return { src: `data:${image.mimeType};base64,${image.data}`, failed: false };
  if (!image.attachmentId) return { src: null, failed: true };
  const loaded = sources[image.attachmentId];
  if (!loaded) return undefined;
  if (!loaded.data) return { src: null, failed: true };
  return { src: `data:${image.mimeType};base64,${loaded.data}`, failed: false };
}
