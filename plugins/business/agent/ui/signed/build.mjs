import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import tailwind from "@tailwindcss/postcss";
import postcss from "postcss";
import { buildPackagePages } from "../../../../../sdk/memstack-plugin-sdk/buildPages.mjs";

const localRequire = createRequire(import.meta.url);
const directory = fileURLToPath(new URL(".", import.meta.url));
const repoRoot = join(directory, "../../../../../");
const webRoot = join(repoRoot, "web/src");
const vendorRoot = join(directory, "vendor");

// Deleted host modules that the chat page still needs live under vendor/.
function preferRepoFile(repoRelative) {
  return [join(vendorRoot, repoRelative), join(repoRoot, repoRelative)].find((path) =>
    existsSync(path),
  );
}
// Theme bytes live in the signed package. The host injects light/dark and language
// when it creates the iframe; this build does not read the host stylesheet.
const packageChrome = await readFile(join(directory, "packageChrome.css"), "utf8");
await buildPackagePages({
  root: fileURLToPath(new URL("../../", import.meta.url)),
  sourceDirectory: "ui/signed",
  entries: {
    dashboard: "WebDashboardPage.tsx",
    chat: "WebChatPage.tsx",
  },
  plugins: [
    {
      name: "page-renderer-dependencies",
      setup(build) {
        build.onResolve({ filter: /^@\/services\/(projectWorkService|runReviewService)$/ }, () => ({
          path: join(directory, "reviewAuthority.ts"),
        }));
        build.onResolve({ filter: /^@\/(components\/common\/Spinner|services\/client\/ApiError)$/ }, ({path}) => ({
          path: join(directory, "../../../../../web/src", path.slice(2) + (path.endsWith("Spinner") ? ".tsx" : ".ts")),
        }));
        build.onResolve({filter: /(?:agentConfigService|^@\/services\/(?:systemService|traceService))$/}, () => ({path: join(directory, "dashboardAuthority.ts")}));
        build.onResolve({filter: /^@\/utils\/date$/}, () => ({path: join(directory, "signedDate.ts")}));
        // The canvas keeps its tabs and the layout in the stores of the Web workbench,
        // which the page reads through the same modules.
        build.onResolve({filter: /^@\/stores\/canvasStore$/}, () => ({path: join(directory, "canvasStore.ts")}));
        build.onResolve({filter: /^@\/stores\/layoutMode$/}, () => ({path: join(webRoot, "stores/layoutMode.ts")}));
        build.onResolve({filter: /^@\/utils\/a2uiDataModel$/}, () => ({path: join(directory, '../web/canvas/a2uiDataModel.ts')}));
        // The original transcript pieces enter the page through these host modules.
        // Only their pure parts are bundled: opening an MCP app needs the shell canvas,
        // and the card that tracks HITL state in the shell is the same card without it.
        build.onResolve({filter: /^@\/components\/agent\/styles$/}, () => ({path: join(directory, '../web/chat/styles.ts')}));
        build.onResolve({filter: /^@\/components\/common$/}, () => ({path: join(webRoot, 'components/common/AppModal.tsx')}));
        build.onResolve({filter: /^@\/components\/agent\/InlineHITLCard$/}, () => ({path: join(directory, '../web/hitl/InlineHITLCard.tsx')}));
        build.onResolve({filter: /^\.\/useMCPAppOpen$/}, () => ({path: join(directory, 'noMCPAppOpen.ts')}));
        build.onResolve({filter: /^@\/utils\/hitlOptionDisplay$/}, () => ({path: join(directory, '../web/hitl/hitlOptionDisplay.ts')}));
        build.onResolve({filter: /^@\/(?:utils\/(?:toolCallTimeline|executionSummary)|i18n\/formatters|components\/agent\/results\/MultiSourceResultsCard|components\/agent\/chat\/AgentSection)$/}, ({path}) => {
          const suffix = path.slice(2) + (path.startsWith("@/components/") ? ".tsx" : ".ts");
          return {path: preferRepoFile(join("web/src", suffix))};
        });
        build.onResolve({filter: /^(?:@desktop\/|@\/components\/agent\/multiAgent\/)/}, ({path}) => {
          const repoRelative = path.startsWith("@desktop/")
            ? join("agi-stack/apps/desktop/src", path.slice(9))
            : join("web/src", path.slice(2));
          const file = preferRepoFile(repoRelative) ?? join(repoRoot, repoRelative);
          return {path: [file, file + ".ts", file + ".tsx"].find((candidate) => existsSync(candidate))};
        });
        build.onResolve({ filter: /^(?:@\/services\/commandService|@business\/agent\/ui\/web\/services\/skillService)$/ }, () => ({path: join(directory, 'chatCatalog.ts')}));
        build.onResolve({ filter: /^@\/services\/projectStatsService$/ }, () => ({path: join(directory, 'chatProjectContext.ts')}));
        build.onResolve({ filter: /^@\/components\/layout\/Resizer$/ }, () => ({path: join(webRoot, 'components/layout/Resizer.tsx')}));
        build.onResolve({ filter: /^@business\/agent\/ui\/web\/chat\/(EmptyState|styles)$/ }, ({path}) => ({
          path: join(directory, '../web/chat', path.endsWith('/styles') ? 'styles.ts' : 'EmptyState.tsx'),
        }));
        build.onResolve({ filter: /^@\/services\/agentService$|^@\/hooks\/useThemeColor$/ }, () => ({path: join(directory, 'chatContextAuthority.ts')}));
        build.onResolve({ filter: /^@\/components\/ui\/lazyAntd$/ }, () => ({path: join(directory, 'chatAnt.ts')}));
        build.initialOptions.supported = { "template-literal": false };
        build.onResolve(
          { filter: /^(?:react|react-dom|react-i18next|i18next)(?:\/.*)?$/ },
          ({ path }) => ({ path: localRequire.resolve(path) }),
        );
        build.onResolve(
          { filter: /^@copilotkit\/a2ui-renderer\/dist\// },
          ({ path }) => ({
            path: join(
              dirname(
                localRequire.resolve("@copilotkit/a2ui-renderer/package.json"),
              ),
              path.slice(path.indexOf("dist/")),
            ),
          }),
        );
      },
    },
    {
      name: "package-tailwind",
      setup(build) {
        build.onLoad(
          { filter: /(?:web|desktop)(?:Chat|Dashboard)\.css$/ },
          async ({ path }) => {
            const result = await postcss([
              tailwind({ base: directory, optimize: true }),
            ]).process((await readFile(path, 'utf8')) + (path.endsWith('webChat.css') ? '\n' + packageChrome : ''), { from: path });
            return { contents: result.css, loader: "css" };
          },
        );
      },
    },
  ],
});
