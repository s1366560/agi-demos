# Signed workbench UI verification

Compare like for like: the original Web workbench with full Web, and the
original Electron workbench with the full Electron profile. The standalone
project package launcher is a separate smoke test, not the comparison baseline.
Use a disposable project with the same authorized fixtures on both branches.
Do not switch the tenant or reuse credentials from a personal project.

## Executable checks

From the repository root:

```sh
corepack pnpm --dir web exec vitest run src/test/fullHost src/test/projectPackages
corepack pnpm --dir web exec playwright test --config playwright.project-packages.config.ts \
  --grep 'signed Agent|desktop Agent|anchored signed pane' --workers=1
corepack pnpm --dir web run build:full
corepack pnpm --dir agi-stack/apps/desktop run build:electron:full
```

The fixture browser suite checks routes, device read-only replay, draft and
focus continuity, and isolation between parent and child pages. It does not
start Electron or a provider. For the native local execution check, use
`src/tests/integration/test_native_package_local_chat.py` with a fixed full
Electron build, a signed Agent archive in a disposable standard project and
its local package registry. It launches through `make -C agi-stack run-desktop`
and runs a synthetic model, not an external provider. Keep the business-source-free
host build check described in the repository README.

## Compare the full workbenches

- Use a wide and narrow window and both themes. Check the left rail, content
  scroll, focus return from the function directory, and localized labels.
- Open a project, create and reopen a conversation, and use back/refresh.
  An unavailable signed page should not fall through to a bundled legacy page.
- In a project with Workspace installed, open the Agent collaboration pane,
  resize with the keyboard, close it and reopen it with an unsent draft.
  The host should not create a second Agent turn or borrow the child grant.
- Switch project or tenant and test disable/re-enable or release rollback.
  The active installation, device grant and history scope must remain distinct.
- Run actual cloud turns only with an application runtime and a test tenant
  provider configured. The standalone project is not proof of cloud readiness.
