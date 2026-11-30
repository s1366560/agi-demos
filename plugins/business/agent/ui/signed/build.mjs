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
        build.initialOptions.supported = { "template-literal": false };
        build.onResolve({ filter: /^@memstack\/plugin-sdk\/page$/ }, () => ({
          path: join(repoRoot, "sdk/memstack-plugin-sdk/src/page/index.ts"),
        }));
        build.onResolve(
          { filter: /^(?:react|react-dom|react-i18next|i18next|antd|zustand|lucide-react)(?:\/.*)?$/ },
          ({ path }) => ({ path: localRequire.resolve(path) }),
        );
        build.onResolve(
          { filter: /^@copilotkit\/a2ui-renderer\/dist\// },
          ({ path }) => ({
            path: join(
              dirname(localRequire.resolve("@copilotkit/a2ui-renderer/package.json")),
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
            ]).process(
              (await readFile(path, "utf8")) + (path.endsWith("webChat.css") ? "\n" + packageChrome : ""),
              { from: path },
            );
            return { contents: result.css, loader: "css" };
          },
        );
      },
    },
  ],
});
