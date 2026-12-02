import { useEffect, useMemo, useRef, useState } from "react";

import {
  pageSearch,
  splitPageLocation,
} from "../../plugin-slots/src/pageLocation";
import { connectPage } from "../../plugin-slots/src/richPageBridge";
import {
  pageDocumentWithStorage,
  verifyPageDocument,
} from "../../plugin-slots/src/richPage";
import {
  createPageStorage,
  windowPageStorage,
} from "../../plugin-slots/src/pageStorage";
import {
  arrived,
  type RequestedAddress,
} from "../../plugin-slots/src/pageArrival";
import type {
  PageTarget,
  RichPage,
} from "../../plugin-slots/src/richPage";
import {
  savePageExport,
  savePageFile,
} from "./savePageExport";
import { printPagePdf } from "./printPagePdf";
import { openPageAddress } from "./openPageAddress";
import { createPageVoiceAuthority } from "./pageVoiceAuthority";

import { packageBase, packageScope } from "./pluginMarketTypes";
import { PackageCatalogView, type Item, type RichPackagePagesProps, type Selected } from "./PackageCatalogView";
export type { RichPackagePagesProps } from "./PackageCatalogView";

function PackageFrame(
  props: Selected & { retired: boolean; onPending(count: number): void },
) {
  const {
    transport,
    target,
    scope: { tenantId, projectId },
    item: {
      pluginId,
      digest,
      page: { id },
    },
  } = props;
  const current = useRef(props);
  current.current = props;
  const subscriptions = useRef(new Set<() => void>());
  useEffect(() => {
    if (props.retired) for (const cancel of subscriptions.current) cancel();
  }, [props.retired]);
  const frame = useRef<HTMLIFrameElement>(null);
  const deviceReview = useRef<AbortController | null>(null);
  useEffect(() => {
    if (props.retired) deviceReview.current?.abort();
    return () => deviceReview.current?.abort();
  }, [props.retired, props.pathname]);
  const stopVoice = useRef<(() => void) | undefined>(undefined);
  useEffect(() => {
    if (props.retired) stopVoice.current?.();
    return () => stopVoice.current?.();
  }, [props.retired, props.pathname]);
  const dispose = useRef<(() => void) | undefined>(undefined);
  // The address of the page can change while it stays loaded: a page that keeps
  // itself mounted reads the new one through its listeners.
  const contextListeners = useRef(new Set<() => void>());
  useEffect(() => {
    for (const notify of contextListeners.current) notify();
  }, [props.pathname]);
  // What the pages of this release stored in this tenant and project.
  const storage = useMemo(
    () =>
      props.principalId ? createPageStorage(
        windowPageStorage(),
        JSON.stringify([props.authorityKey, props.principalId, tenantId, projectId, pluginId]),
      ) : undefined,
    [props.authorityKey, props.principalId, tenantId, projectId, pluginId],
  );
  const [loaded, setLoaded] = useState<{ page: RichPage; html: string } | null>(
    null,
  );
  const [error, setError] = useState("");
  const [ready, setReady] = useState(false);
  const [sourceCapturing, setSourceCapturing] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [anchors, setAnchors] = useState<
    Record<string, { target: string; rect: number[]; search: string }>
  >({});
  useEffect(() => {
    if (ready && !props.retired && !error) {
      current.current.onStatus?.({ pluginId, digest, pageId: id, ready: true });
    }
  }, [props.retired, ready, error, pluginId, digest, id]);
  useEffect(() => {
    const controller = new AbortController();
    const query = new URLSearchParams({
      ...packageScope(tenantId, projectId),
      expected_digest: digest,
      target,
      page_id: id,
    });
    void transport<RichPage>(
      packageBase(projectId) +
        "/" +
        encodeURIComponent(pluginId) +
        "/ui?" +
        query,
      {
        signal: controller.signal,
      },
    )
      .then(async (page) => ({
        page,
        html: await verifyPageDocument(page, target, digest, id),
      }))
      .then((value) => {
        if (!controller.signal.aborted) setLoaded(value);
      })
      .catch((cause: unknown) => {
        if (controller.signal.aborted) return;
        const reason =
          cause instanceof Error ? cause.message : "page_load_failed";
        setError(reason);
        current.current.onStatus?.({
          pluginId,
          digest,
          pageId: id,
          ready: false,
          error: reason,
        });
      });
    return () => {
      controller.abort();
      dispose.current?.();
    };
  }, [transport, target, tenantId, projectId, pluginId, digest, id, attempt]);

  function connect() {
    dispose.current?.();
    if (!loaded || !frame.current?.contentWindow) return;
    const { page, html } = loaded;
    const host = new MessageChannel();
    let close: (() => void) | undefined;
    let alive = true;
    const watchdog = setTimeout(() => {
      if (!alive) return;
      setError("page_runtime_unavailable");
      current.current.onStatus?.({
        pluginId,
        digest,
        pageId: id,
        ready: false,
        error: "page_runtime_unavailable",
      });
      dispose.current?.();
    }, 15000);
    dispose.current = () => {
      alive = false;
      clearTimeout(watchdog);
      stopVoice.current?.();
      close?.();
      host.port1.close();
    };
    host.port1.onmessage = (event) => {
      if (
        !alive ||
        close ||
        event.data !== "memstack.page.connect" ||
        event.ports.length !== 1
      )
        return;
      const path =
        packageBase(projectId) +
        "/" +
        encodeURIComponent(pluginId) +
        "/commands";
      const voice = createPageVoiceAuthority({
        tenantId,
        projectId,
        pluginId,
        locale: current.current.locale || navigator.language,
        open: current.current.openVoiceSocket,
        authorize: (conversation, signal) =>
          transport(path, {
            method: "POST",
            signal,
            body: {
              ...packageScope(tenantId, projectId),
              expected_digest: digest,
              command_id: page.voice_authorization,
              payload: { conversation_id: conversation },
            },
          }),
      });
      stopVoice.current = voice.stop;
      close = connectPage(event.ports[0]!, page, {
        supportsEventStream: typeof current.current.streamCommand === "function",
        ...(current.current.openVoiceSocket ? { voice } : {}),
        scope: { tenantId, projectId },
        target,
        get pathname() {
          return current.current.pathname;
        },
        locale:
          current.current.locale ||
          document.documentElement.lang ||
          navigator.language,
        isRetired: () => current.current.retired,
        onRetire: (cancel) => {
          subscriptions.current.add(cancel);
          return () => { subscriptions.current.delete(cancel); };
        },
        pendingChanged: (count) => current.current.onPending(count),
        status(loaded) {
          clearTimeout(watchdog);
          if (loaded) {
            setReady(true);
          } else {
            setError("page_execution_failed");
            current.current.onStatus?.({
              pluginId,
              digest,
              pageId: id,
              ready: false,
              error: "page_execution_failed",
            });
            dispose.current?.();
          }
        },
        saveCsv: (text, signal) =>
          savePageExport(
            text,
            signal,
            current.current.locale || navigator.language,
            current.current.saveNativeExport,
          ),
        saveFile: (name, file, signal) =>
          savePageFile(
            name,
            file,
            file.type,
            signal,
            current.current.locale || navigator.language,
            current.current.saveNativeExport,
          ),
        ...(current.current.printDocument
          ? {
              printPdf: (name: string, html: string, signal: AbortSignal) =>
                printPagePdf(
                  name,
                  html,
                  signal,
                  current.current.locale || navigator.language,
                  current.current.saveNativeExport,
                  current.current.printDocument!,
                ),
            }
          : {}),
        pointerCapture: setSourceCapturing,
        anchorSlot(name, targetPage, rect, search) {
          if (current.current.inSlot) throw new Error("page_slot_denied");
          const query = pageSearch(search, true);
          setAnchors((previous) => {
            const next = { ...previous };
            if (rect) next[name] = { target: targetPage, rect, search: query };
            else delete next[name];
            return next;
          });
        },
        ...(current.current.reviewDevice ? { reviewDevice: (signal: AbortSignal) => {
          if (current.current.retired || !current.current.reviewDevice)
            throw new Error("page_capability_unavailable");
          if (deviceReview.current)
            throw new Error("device_review_unavailable");
          const controller = new AbortController();
          deviceReview.current = controller;
          return current.current
            .reviewDevice(
              pluginId,
              digest,
              AbortSignal.any([signal, controller.signal]),
            )
            .finally(() => {
              deviceReview.current = null;
            });
        } } : {}),
        openPage: (pluginId, pageId, destination) =>
          current.current.openPage(pluginId, pageId, destination),
        navigate: (newPath, options) =>
          current.current.navigate(newPath, options),
        contextChanged(listener) {
          contextListeners.current.add(listener);
          return () => contextListeners.current.delete(listener);
        },
        ...(storage ? { storage } : {}),
        openUrl: (url, signal) => {
          if (current.current.openUrl) return current.current.openUrl(url);
          return openPageAddress(
            url,
            signal,
            current.current.locale || navigator.language,
            target,
          );
        },
        invoke(name, payload, signal, progress) {
          const body = {
            ...packageScope(tenantId, projectId),
            expected_digest: digest,
            command_id: name,
            ...(payload === undefined ? {} : { payload }),
          };
          if (progress) {
            if (!current.current.streamCommand)
              return Promise.reject(new Error("package_stream_unavailable"));
            return current.current.streamCommand(
              path + "?stream=true",
              body,
              signal,
              progress,
            );
          }
          return transport(path, { method: "POST", body, signal });
        },
        ...(current.current.invokeDevice && current.current.readDeviceTools ? {
          readDeviceTools: (signal) =>
            current.current.readDeviceTools!(pluginId, digest, current.current.principalId, signal),
          device: (name, payload, signal) =>
            current.current.invokeDevice!({ principalId: current.current.principalId, pluginId, digest, tool: name, payload: payload ?? {}, signal }),
        } : {}),
      });
      host.port1.close();
    };
    frame.current.contentWindow.postMessage(
      {
        type: "memstack.page.open",
        title: page.title,
        document: pageDocumentWithStorage(html, storage?.snapshot() ?? {}),
      },
      "*",
      [host.port2],
    );
  }
  if (error)
    return (
      <div role="alert">
        {error}
        {props.inSlot && (
          <button
            type="button"
            onClick={() => {
              setError("");
              setLoaded(null);
              setReady(false);
              setAttempt((previous) => previous + 1);
            }}
          >
            {props.locale?.startsWith("zh") ? "重试" : "Retry"}
          </button>
        )}
      </div>
    );
  if (!loaded) return null;
  const frameUrl = new URL(
    target === "web"
      ? "/memstack-package-frame.html"
      : "./memstack-package-frame.html",
    location.href,
  ).href;
  const surface = (
    <iframe
      ref={frame}
      title={loaded.page.title}
      src={frameUrl}
      sandbox="allow-scripts allow-forms"
      onLoad={connect}
      data-release-digest={digest}
      data-page-ready={ready}
      style={{
        display: "block",
        width: "100%",
        ...(props.inSlot ? { height: "100%" } : {}),
        minHeight: props.inSlot
          ? 0
          : loaded.page.workbench
            ? "var(--workbench-frame-height, calc(100dvh - 6rem))"
            : "65vh",
        border: 0,
      }}
    />
  );
  if (!loaded.page.anchored_slots || props.inSlot) return surface;
  return (
    <div style={{ position: "relative", overflow: "hidden" }}>
      {surface}
      {!props.retired &&
        Object.entries(anchors).map(([name, anchor]) => {
          const targetItem = props.catalog?.find(
            (candidate) =>
              candidate.pluginId + "/" + candidate.page.id === anchor.target &&
              candidate.page.contributes_to === pluginId + "/" + name,
          );
          const [left, top, width, height] = anchor.rect;
          return (
            <section
              key={name}
              aria-label={targetItem?.page.title || name}
              style={{
                position: "absolute",
                left,
                top,
                width,
                height,
                overflow: "hidden",
                pointerEvents: sourceCapturing ? "none" : "auto",
              }}
            >
              {targetItem ? (
                <PageRelease
                  key={JSON.stringify([anchor.target, anchor.search])}
                  {...props}
                  inSlot
                  item={targetItem}
                  pathname={
                    "/" +
                    pageSearch(
                      anchor.search,
                      false,
                      targetItem.page.query_params ?? [],
                    )
                  }
                  onStatus={() => {}}
                />
              ) : (
                <div role="status">
                  {props.locale?.startsWith("zh")
                    ? "当前项目未安装所需插件"
                    : "The required package is unavailable in this project"}
                  {" · "}
                  {anchor.target}
                  {props.backToMarket}
                </div>
              )}
            </section>
          );
        })}
    </div>
  );
}

function PageDiagnostics({
  target,
  locale,
  plugin,
  page,
  selected,
  actual,
  error,
}: {
  target: PageTarget;
  locale: string;
  plugin: string;
  page: string;
  selected: string;
  actual?: string | undefined;
  error?: string | undefined;
}) {
  const zh = locale.startsWith("zh");
  return (
    <details>
      <summary>{zh ? "页面诊断" : "Page diagnostics"}</summary>
      <dl style={{ overflowWrap: "anywhere" }}>
        <dt>{zh ? "运行端" : "Renderer"}</dt>
        <dd>{target}</dd>
        <dt>{zh ? "插件页面" : "Package page"}</dt>
        <dd>
          {plugin} / {page}
        </dd>
        <dt>{zh ? "项目选择的摘要" : "Selected digest"}</dt>
        <dd>
          <code>{selected}</code>
        </dd>
        <dt>{zh ? "实际装载的摘要" : "Loaded digest"}</dt>
        <dd>
          <code>{actual ?? (zh ? "尚未装载" : "Not loaded")}</code>
        </dd>
        {error && (
          <>
            <dt>{zh ? "装载错误" : "Load error"}</dt>
            <dd>{error}</dd>
          </>
        )}
      </dl>
    </details>
  );
}

/**
 * A guest that replaces its own filters already holds the new view and keyboard
 * focus, and a guest that keeps itself mounted holds them at any address of its
 * page. Every other address change loads the page again.
 */
function RoutedPageRelease(props: Selected) {
  const { pathname, search, hash } = splitPageLocation(props.pathname);
  const address = pathname + pageSearch(search) + hash;
  const requested = useRef<RequestedAddress | null>(null);
  const [view, setView] = useState({ address, generation: 0 });
  if (view.address !== address) {
    const arrival = requested.current;
    requested.current = null;
    setView({
      address,
      generation:
        view.generation +
        (arrived(arrival, address, performance.now()) ? 0 : 1),
    });
  }
  return (
    <PageRelease
      key={view.generation}
      {...props}
      navigate={(path, options) => {
        const next = splitPageLocation(path);
        if (
          options?.keepMounted ||
          (options?.replace && next.pathname === pathname)
        )
          requested.current = {
            address: next.pathname + pageSearch(next.search) + next.hash,
            at: performance.now(),
          };
        // The router learns replace or push; a host may keep the address shape of a page that stays.
        props.navigate(path, {
          ...(options?.replace ? { replace: true } : {}),
          ...(options?.keepMounted ? { keepMounted: true } : {}),
          ...(options?.pluginId ? { pluginId: options.pluginId } : {}),
        });
      }}
    />
  );
}

function PageRelease(props: Selected) {
  const { item } = props;
  const [active, setActive] = useState<Item | null>(null);
  const [failure, setFailure] = useState<{
    digest: string;
    reason: string;
  } | null>(null);
  const preparing = active && active.digest !== item.digest;
  const [draining, setDraining] = useState<Item[]>([]);
  const pending = useRef(new Map<string, number>());
  const visible = active?.digest ?? item.digest;
  const releases = [
    ...draining.filter(
      (previous) =>
        previous.digest !== item.digest && previous.digest !== visible,
    ),
    ...(preparing ? [active, item] : [item]),
  ];

  return (
    <>
      {releases.map((release) => (
        <div
          key={release.digest}
          hidden={release.digest !== visible}
          style={props.inSlot ? { height: "100%" } : undefined}
        >
          <PackageFrame
            {...props}
            item={release}
            retired={release.digest !== item.digest}
            onPending={(count) => {
              if (count) pending.current.set(release.digest, count);
              else {
                pending.current.delete(release.digest);
                setDraining((previous) =>
                  previous.some((entry) => entry.digest === release.digest)
                    ? previous.filter(
                        (entry) => entry.digest !== release.digest,
                      )
                    : previous,
                );
              }
            }}
            onStatus={(status) => {
              props.onStatus?.(status);
              if (status.digest !== item.digest) return;
              if (status.ready) {
                if (
                  active &&
                  active.digest !== item.digest &&
                  pending.current.has(active.digest)
                ) {
                  setDraining((previous) => [
                    ...previous.filter(
                      (entry) => entry.digest !== active.digest,
                    ),
                    active,
                  ]);
                }
                setActive(release);
                setFailure(null);
              } else if (status.error) {
                if (active?.digest === status.digest) setActive(null);
                setFailure({ digest: status.digest, reason: status.error });
              }
            }}
          />
        </div>
      ))}
      {preparing && failure?.digest === item.digest && (
        <p
          role="alert"
          style={
            props.inSlot
              ? {
                  position: "absolute",
                  insetInline: 0,
                  top: 0,
                  background: "Canvas",
                  color: "CanvasText",
                }
              : undefined
          }
        >
          {failure.reason}
        </p>
      )}
      {!props.inSlot && props.diagnostics && (
        <PageDiagnostics
          target={props.target}
          locale={
            props.locale || document.documentElement.lang || navigator.language
          }
          plugin={item.pluginId}
          page={item.page.id}
          selected={item.digest}
          actual={active?.digest}
          error={failure?.digest === item.digest ? failure.reason : undefined}
        />
      )}
    </>
  );
}

export function RichPackagePages(props: RichPackagePagesProps) {
  const { tenantId, projectId } = props.scope;
  return (
    <PackageCatalogView
      Page={RoutedPageRelease}
      key={JSON.stringify([props.authorityKey, tenantId, projectId, props.target])}
      {...props}
    />
  );
}
