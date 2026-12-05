import { useEffect, useMemo, type ComponentType, type ReactNode } from "react";
import {
  pageSearch,
  routeMatchPaths,
  splitPageLocation,
} from "../../plugin-slots/src/pageLocation";
import {
  menuPath,
  routeRank,
  type DevicePageCall,
  type PackagePage,
  type PageScope,
  type PageTarget,
} from "../../plugin-slots/src/richPage";
import type { OpenVoiceSocket } from "../../plugin-slots/src/pageVoice";
import type { MarketplaceTransport } from "./client";
import type { PagePrinter } from "./printPagePdf";
import type { PageFileSaver } from "./savePageExport";
import { usePackageCatalog } from "./usePackageCatalog";

export interface RichPackagePagesProps {
  scope: PageScope;
  /** Stable authenticated account (including server on native clients), when available locally. */
  authorityKey?: string | undefined;
  target: PageTarget;
  transport: MarketplaceTransport;
  pathname: string;
  navigate(
    path: string,
    options?: {
      replace?: boolean;
      /** The page asked to stay as it is at the new address. */
      keepMounted?: boolean;
      pluginId?: string;
    },
  ): void;
  management?: ReactNode;
  pluginId?: string;
  unmatched?: ReactNode;
  backToMarket?: ReactNode;
  managementLabel?: string;
  invokeDevice?: DevicePageCall;
  readDeviceTools?(
    pluginId: string,
    digest: string,
    principalId: string | null,
    signal: AbortSignal,
  ): Promise<readonly string[]>;
  /** Save a file of a page through the window of a native host, under the name it was given. */
  saveNativeExport?: PageFileSaver;
  /** Print a document of a page to a PDF file. A host without one does not offer it. */
  printDocument?: PagePrinter;
  /** Open an address of the web for a page. The workbench window is used unless a host has its own. */
  openUrl?(url: string): void;
  reviewDevice?(pluginId: string, digest: string, signal: AbortSignal): Promise<void>;
  openVoiceSocket?: OpenVoiceSocket;
  streamCommand?: (
    path: string,
    body: Record<string, unknown>,
    signal: AbortSignal,
    onEvent: (value: unknown) => void,
  ) => Promise<unknown>;
  revision?: number;
  locale?: string;
  onStatus?: (status: {
    pluginId: string;
    digest: string;
    pageId: string;
    ready: boolean;
    error?: string;
  }) => void;
  /** Offer the installed pages in a menu. A host with its own navigation turns this off. */
  pageMenu?: boolean;
  /** Show the selected and loaded release digests below the page. */
  diagnostics?: boolean;
}

export type Item = { pluginId: string; digest: string; page: PackagePage };
export type Selected = RichPackagePagesProps & {
  item: Item;
  principalId: string | null;
  catalog?: Item[];
  inSlot?: boolean;
  openPage(pluginId: string, pageId: string, destination?: string): void;
};

export function PackageCatalogView({
  Page,
  ...props
}: RichPackagePagesProps & { Page: ComponentType<Selected> }) {
  const { scope, target, transport, revision = 0 } = props;
  const { pathname } = splitPageLocation(props.pathname);
  const { tenantId, projectId } = scope;
  const {
    items: releases,
    principalId,
    loaded,
    error,
  } = usePackageCatalog(transport, tenantId, projectId, revision, props.authorityKey);
  const items = useMemo(
    () =>
      releases.flatMap((release) =>
        release.actual_digest && (release.status === "enabled" || release.status === "failed")
          ? (release.pages ?? [])
              .filter((page) => page.targets.includes(target))
              .map((page) => ({
                pluginId: release.plugin_id,
                digest: release.actual_digest!,
                page,
              }))
          : [],
      ),
    [releases, target],
  );

  let bestRank: string | null = null;
  let selected: Item | undefined;
  const navigable = props.pluginId ? items.filter((i) => i.pluginId === props.pluginId) : items;
  for (const item of navigable) {
    for (const route of item.page.routes) {
      for (const candidate of routeMatchPaths(pathname, scope)) {
        const rank = routeRank(route, candidate, scope);
        if (rank !== null && (bestRank === null || rank > bestRank)) {
          selected = item;
          bestRank = rank;
        }
      }
    }
  }
  function openPage(pluginId: string, pageId: string, destination?: string) {
    const targetPage = items.find((item) => item.pluginId === pluginId && item.page.id === pageId);
    if (!targetPage) throw new Error("page_destination_unavailable");
    if (destination !== undefined) {
      const { pathname, search, hash } = splitPageLocation(destination);
      if (
        !targetPage.page.routes.some((route) =>
          routeMatchPaths(pathname, scope).some(
            (candidate) => routeRank(route, candidate, scope) !== null,
          ),
        )
      )
        throw new Error("page_navigation_denied");
      const query = pageSearch(search, true, targetPage.page.query_params ?? []);
      props.navigate(pathname + query + hash, { pluginId });
      return;
    }
    const path = targetPage.page.routes.map((route) => menuPath(route, scope)).find(Boolean);
    if (!path) throw new Error("page_destination_unavailable");
    props.navigate(path, { pluginId });
  }
  const links = navigable.flatMap((item) => {
    const path = item.page.routes.map((route) => menuPath(route, scope)).find(Boolean);
    return path ? [{ item, path }] : [];
  });
  const home = (links.find(({ item }) => item.page.home) ?? links[0])?.path;
  const atHome = ["/", "/index.html", ""].includes(pathname);
  const atManagement = ["/plugins", "/plugins/", "/project-packages.html"].includes(pathname);
  const zh = (props.locale || document.documentElement.lang || navigator.language).startsWith("zh");
  const managementLabel = props.managementLabel ?? (zh ? "管理插件" : "Manage plugins");
  useEffect(() => {
    if (atHome && home) props.navigate(home, { replace: true });
  }, [atHome, home, props.navigate]);

  if (props.unmatched !== undefined && !selected) {
    if (!loaded && !error) return null;
    if (error && props.pluginId)
      return (
        <>
          <p role="alert">{error}</p>
          {props.unmatched}
        </>
      );
    return props.unmatched;
  }
  const slots = new Set(selected?.page.slots?.map((name) => selected.pluginId + "/" + name));
  const embedded = items.filter((i) => i.page.contributes_to && slots.has(i.page.contributes_to));
  const workbenchReturn =
    selected?.page.workbench && props.target === "web" && props.management == null
      ? props.backToMarket
      : null;
  const pageMenu =
    props.pageMenu !== false && (!selected?.page.workbench || props.management != null);
  return (
    <div className="project-business-pages" data-testid="project-business-pages">
      {(pageMenu || (props.backToMarket && !workbenchReturn) || props.management != null) && (
        <nav
          className="project-business-navigation"
          aria-label={zh ? "项目导航" : "Project navigation"}
        >
          {props.backToMarket}
          {pageMenu && (
            <label>
              {zh ? "业务页面" : "Applications"}
              <select
                value={links.find(({ item }) => item === selected)?.path ?? ""}
                onChange={(event) => props.navigate(event.target.value)}
              >
                <option value="" disabled>
                  {selected?.page.title ?? (zh ? "选择页面" : "Choose a page")}
                </option>
                {links.map(({ item, path }) => (
                  <option key={item.pluginId + "/" + item.page.id} value={path}>
                    {item.page.title}
                  </option>
                ))}
              </select>
            </label>
          )}
          {props.management != null && (
            <button
              type="button"
              aria-current={atManagement ? "page" : undefined}
              onClick={() => props.navigate("/plugins")}
            >
              {managementLabel}
            </button>
          )}
        </nav>
      )}
      {error &&
        (loaded ? (
          <p role="status">
            {zh ? "暂时无法更新插件目录" : "The package list could not be refreshed"} · {error}
          </p>
        ) : (
          <p role="alert">{error}</p>
        ))}
      {atManagement ? (
        props.management
      ) : selected ? (
        <Page
          key={JSON.stringify([
            principalId,
            tenantId,
            projectId,
            selected.pluginId,
            selected.page.id,
            props.locale,
          ])}
          {...props}
          principalId={principalId}
          openPage={openPage}
          item={selected}
          catalog={items}
        />
      ) : (
        !error &&
        (!loaded || (atHome && home) ? (
          <p role="status">{zh ? "正在加载…" : "Loading…"}</p>
        ) : (
          <p role="status">
            {atHome
              ? zh
                ? "此项目尚无可打开的业务页面。"
                : "This project has no available application pages."
              : zh
                ? "此页面在当前项目中不可用。"
                : "This page is unavailable in this project."}
          </p>
        ))
      )}
      {embedded.map((item) => (
        <section
          key={JSON.stringify([
            principalId,
            tenantId,
            projectId,
            selected?.pluginId,
            pathname,
            item.pluginId,
            item.page.id,
            props.locale,
          ])}
          aria-label={item.page.title}
        >
          <Page
            {...props}
            principalId={principalId}
            item={item}
            openPage={openPage}
            onStatus={() => {}}
            navigate={(path, options) =>
              props.navigate(path, { ...options, pluginId: item.pluginId })
            }
          />
        </section>
      ))}
      {workbenchReturn && (
        <nav className="project-business-navigation" aria-label={managementLabel}>
          {workbenchReturn}
        </nav>
      )}
    </div>
  );
}
