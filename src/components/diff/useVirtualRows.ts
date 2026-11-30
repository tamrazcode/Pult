import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { RefObject } from "react";

export interface VirtualItem {
  index: number;
  key: string;
  offsetTop: number;
  height: number;
}

export interface UseVirtualRowsOptions {
  count: number;
  getItemKey: (index: number) => string;
  scrollRef: RefObject<HTMLElement | null>;
  estimateHeight: (index: number) => number;
  overscan?: number;
  /** JSDOM has no layout; this keeps the first slice mounted. */
  fallbackViewportHeight?: number;
  /** Keys kept mounted outside the slice (an open inline editor keeps focus). */
  keepMountedKeys?: readonly string[];
}

interface RowLayout {
  keys: string[];
  heights: number[];
  offsets: number[];
  totalHeight: number;
  indexByKey: Map<string, number>;
}

/** Fixed-list virtualizer with optional dynamic row measurement (ResizeObserver). */
export function useVirtualRows({
  count,
  getItemKey,
  scrollRef,
  estimateHeight,
  overscan = 4,
  fallbackViewportHeight = 600,
  keepMountedKeys,
}: UseVirtualRowsOptions) {
  const heights = useRef(new Map<string, number>());
  const elements = useRef(new Map<string, HTMLElement>());
  const observer = useRef<ResizeObserver | null>(null);
  const keyByElement = useRef(new WeakMap<Element, string>());
  const [heightsVersion, setHeightsVersion] = useState(0);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportHeight, setViewportHeight] = useState(fallbackViewportHeight);

  // Offsets depend only on the row list and measured heights: cache them so a
  // scroll reuses the arrays instead of rebuilding O(N) every frame.
  const layout = useMemo<RowLayout>(() => {
    // heightsVersion is the invalidation signal after a row measurement.
    void heightsVersion;
    const keys = new Array<string>(count);
    const rowHeights = new Array<number>(count);
    const offsets = new Array<number>(count);
    const indexByKey = new Map<string, number>();
    let totalHeight = 0;
    for (let i = 0; i < count; i += 1) {
      const key = getItemKey(i);
      keys[i] = key;
      indexByKey.set(key, i);
      const height = heights.current.get(key) ?? estimateHeight(i);
      rowHeights[i] = height;
      offsets[i] = totalHeight;
      totalHeight += height;
    }
    return { keys, heights: rowHeights, offsets, totalHeight, indexByKey };
  }, [count, estimateHeight, getItemKey, heightsVersion]);
  const layoutRef = useRef(layout);
  layoutRef.current = layout;

  const onScroll = useCallback(() => {
    const element = scrollRef.current;
    if (!element) return;
    setScrollTop(element.scrollTop);
    if (element.clientHeight > 0) setViewportHeight(element.clientHeight);
  }, [scrollRef]);
  const onScrollRef = useRef(onScroll);
  onScrollRef.current = onScroll;

  const applyHeight = useCallback(
    (key: string, next: number) => {
      if (next <= 0) return;
      const current = layoutRef.current;
      const index = current.indexByKey.get(key);
      if (index === undefined) return;
      const previous = heights.current.get(key) ?? current.heights[index];
      const delta = next - previous;
      if (Math.abs(delta) < 0.5) return;
      heights.current.set(key, next);

      const scrollElement = scrollRef.current;
      // A row above the viewport changed size: keep the visible content still.
      if (scrollElement) {
        // Cached offsets predate earlier measurements in this notification,
        // so only an actual change pays for summing the current heights.
        let offset = 0;
        for (let i = 0; i < index; i += 1) {
          offset += heights.current.get(current.keys[i]) ?? current.heights[i];
        }
        if (offset < scrollElement.scrollTop) {
          scrollElement.scrollTop += delta;
          setScrollTop(scrollElement.scrollTop);
        }
      }
      setHeightsVersion((value) => value + 1);
    },
    [scrollRef],
  );
  // The observer is created once and must always call the current closure.
  const applyHeightRef = useRef(applyHeight);
  applyHeightRef.current = applyHeight;

  const measureElement = useCallback(
    (key: string, element: HTMLElement | null) => {
      if (!element) {
        const previous = elements.current.get(key);
        if (previous) {
          observer.current?.unobserve(previous);
          keyByElement.current.delete(previous);
        }
        elements.current.delete(key);
        return;
      }
      elements.current.set(key, element);
      keyByElement.current.set(element, key);
      observer.current?.observe(element);
      applyHeight(key, element.getBoundingClientRect().height);
    },
    [applyHeight],
  );

  useEffect(() => {
    onScroll();
  }, [onScroll]);

  // One observer for the scroll element and every mounted row. Re-observing
  // the map also covers rows mounted before this effect first ran.
  useEffect(() => {
    if (typeof ResizeObserver === "undefined") return;
    const resizeObserver = new ResizeObserver((entries) => {
      for (const entry of entries) {
        const entryKey = keyByElement.current.get(entry.target);
        if (entryKey !== undefined) {
          applyHeightRef.current(
            entryKey,
            (entry.target as HTMLElement).getBoundingClientRect().height,
          );
        } else if (entry.target === scrollRef.current) {
          onScrollRef.current();
        }
      }
    });
    observer.current = resizeObserver;
    for (const element of elements.current.values()) resizeObserver.observe(element);
    const scrollElement = scrollRef.current;
    if (scrollElement) resizeObserver.observe(scrollElement);
    return () => {
      resizeObserver.disconnect();
      if (observer.current === resizeObserver) observer.current = null;
    };
  }, [scrollRef]);

  // Content shrinking must not leave scrollTop past the new end.
  useEffect(() => {
    const element = scrollRef.current;
    if (!element) return;
    const max = Math.max(0, layout.totalHeight - element.clientHeight);
    if (element.scrollTop > max) {
      element.scrollTop = max;
      setScrollTop(max);
    }
  }, [layout.totalHeight, scrollRef]);

  const { keys, heights: rowHeights, offsets, totalHeight } = layout;

  // First row whose bottom is inside the viewport.
  let low = 0;
  let high = count;
  while (low < high) {
    const mid = (low + high) >> 1;
    if (offsets[mid] + rowHeights[mid] <= scrollTop) low = mid + 1;
    else high = mid;
  }
  const start = Math.max(0, low - overscan);

  // First row whose top is below the viewport bottom.
  low = start;
  high = count;
  const bottom = scrollTop + viewportHeight;
  while (low < high) {
    const mid = (low + high) >> 1;
    if (offsets[mid] < bottom) low = mid + 1;
    else high = mid;
  }
  const end = Math.min(count, low + overscan);

  const virtualItems: VirtualItem[] = [];
  for (let i = start; i < end; i += 1) {
    virtualItems.push({
      index: i,
      key: keys[i],
      offsetTop: offsets[i],
      height: rowHeights[i],
    });
  }
  if (keepMountedKeys && keepMountedKeys.length > 0) {
    for (const key of keepMountedKeys) {
      const index = layout.indexByKey.get(key);
      if (index === undefined) continue;
      if (virtualItems.some((item) => item.index === index)) continue;
      virtualItems.push({
        index,
        key,
        offsetTop: offsets[index],
        height: rowHeights[index],
      });
    }
    virtualItems.sort((a, b) => a.index - b.index);
  }

  return { totalHeight, virtualItems, measureElement, onScroll };
}
