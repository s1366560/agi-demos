// Shared Chromium and Electron scenarios. Verify UI changes against both
// the authenticated service's stored grants and a disposable filesystem.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const reads = ['glob', 'grep', 'list', 'read'];
const writes = ['bash', 'edit', 'patch', 'write'];
const mcpName = 'mcp__reports__summary';

// Ephemeral read-only MCP stdio fixture. There are no file or network calls.
const mcpFixture = `
import json,sys
for line in sys.stdin:
    message = json.loads(line)
    if 'id' not in message:
        continue
    method = message['method']
    if method == 'initialize':
        result = {'capabilities': {'tools': {}}, 'serverInfo': {'name':'reports', 'version':'1'},
                  'protocolVersion': message['params']['protocolVersion']}
    elif method == 'tools/list':
        result = {'tools':[{'name':'summary','description':'Read a sample report.',
                  'inputSchema':{'type':'object'},'annotations':{'readOnlyHint':True}}]}
    elif method == 'tools/call':
        assert message['params']['name'] == 'summary'
        result = {'content':[{'type':'text','text':'Report sample 84'}]}
    else:
        raise ValueError('unexpected method')
    print(json.dumps({'jsonrpc':'2.0','id':message['id'],'result':result}), flush=True)
`;

const mcpDecisions = `
def decide_mcp(context):
    if context['request'] not in ('read sample report', 'check revoked report'):
        return decide(context)
    name = '${mcpName}'
    granted = name in {t['name'] for t in context['tools']}
    if context['request'] == 'check revoked report':
        assert not granted
        return answer('Report access is off.')
    assert granted
    if not context['updates']:
        return {'action':'tool','tool':name,'text':'Checking sample report.','arguments':{}}
    assert 'Report sample 84' in str(context['updates'])
    return answer('Report returned 84.')
s.decide = decide_mcp
`;

// Playwright's waitForFunction checks the immediate return value. An async
// predicate can resolve the first poll with a Promise of false.
async function waitForTask(page, api, matches) {
  const deadline = Date.now() + 16000;
  while (Date.now() < deadline) {
    const {tasks} = await api(page, 'p/agistack.bot/snapshot');
    const completed = tasks.find(matches);
    if (completed) return completed;
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw new Error('Task did not reach its expected state');
}

module.exports = function permissions(page, workspace, api, shot, reply, python, electron) {
  const app = page.locator('.bot-app');
  const dialog = app.locator('dialog.bot-modal[open]');
  const rail = app.locator('.bot-rail');
  const transcript = app.locator('.bot-thread');
  const button = (scope, name) => scope.getByRole('button', {name, exact:true});
  const click = name => button(dialog, name).click();
  const radio = name => dialog.getByRole('radio', {name, exact:true});
  const snapshot = () => api(page, 'p/agistack.bot/snapshot');
  const saved = async (name = 'Coordinator') => {
    const bot = (await snapshot()).bots.find(b => b.name === name);
    assert(bot, 'Missing Bot ' + name);
    return bot;
  };
  const close = async name => {
    await click(name);
    await dialog.waitFor({state:'hidden'});
  };
  const edit = async () => {
    await button(app, 'Bot settings').click();
    await click('Workspace & permissions');
  };
  const save = async (confirm = true) => {
    assert.equal(await dialog.getByText(/\b(glob|grep|bash|patch)\b/).count(),0);
    if (confirm) await click('Save');
    await close(confirm ? 'Confirm and save' : 'Save');
  };
  const {chooseFolder, stored} = require('./bot_folder.cjs')(dialog, workspace, electron);
  const expectDefaults = async () => {
    assert.equal(await dialog.getByRole('radio').count(), 3, 'Expected exactly three workspace approval modes');
    assert(await radio('Ask before action').isChecked());
    assert(await radio('Automatic').isDisabled());
    assert.equal(await dialog.getByRole('checkbox').count(), 0);
    assert.equal(await dialog.getByRole('searchbox').count(), 0);
    assert.equal(await button(dialog, 'Remove workspace').count(), 0);
    assert.equal(await dialog.getByText(/agent:default|acp:fixture/).count(), 0);
  };
  const checkCreated = async (name, bound) => {
    const bot = await saved(name);
    assert.equal(bot.workspace, bound ? stored('review-alpha') : '');
    assert.equal(bot.approval_mode, 'ask_before_action');
    assert.deepEqual(bot.tools.sort(), bound ? [...reads,...writes].sort() : []);
    assert.deepEqual(bot.preapproved, []);
    assert.deepEqual(bot.targets, [], 'Model recommendations must not grant access');
    assert(!bot.allow_network && !bot.allow_public_links && !bot.acp_grants?.length);
  };
  const connect = async () => {
    await button(rail, 'Connections').click();
    for (const peer of ['Reviewer', 'agent:default', 'acp:fixture', 'acp:host']) {
      const box = dialog.getByLabel(peer, {exact:true});
      assert(!await box.isChecked());
      await box.check();
    }
    assert(!await dialog.getByLabel('Allow terminal network access').isChecked());
    assert(!await dialog.getByLabel(/Allow adding and refreshing public HTTPS links/).isChecked());
    await shot('connections');
    await click('Save');
    await close('Confirm and save');
    const bot = await saved();
    assert.deepEqual(bot.targets.sort(), ['bot:'+(await saved('Reviewer')).id,
      'agent:default','acp:fixture','acp:host'].sort());
    assert.equal(bot.approval_mode, 'ask_before_action');
  };
  const writeFixture = async ask => {
    const file = path.join(workspace, 'review-alpha', 'approval.txt');
    assert(!fs.existsSync(file));
    const task = await reply('write fixture');
    if (ask) {
      const card = transcript.locator('.bot-alert').filter({hasText:'Approval needed'});
      await card.getByText('write', {exact:true}).waitFor();
      assert(!fs.existsSync(file));
      await shot('permissions-approval');
      // A broader grant only affects later requests. The first write is
      // still tied to the exact authorization card shown before this edit.
      const pending = async () => (await snapshot()).tasks.find(t => t.task_id === task);
      const approval = (await pending()).approval_id;
      assert(approval);
      await edit();
      await radio('Automatic').check();
      await shot('permissions-auto');
      await save();
      assert.equal((await pending()).approval_id,approval);
      assert(!fs.existsSync(file));
      await button(card, 'Approve once').click();
    }
    await waitForTask(page, api, t => t.task_id === task && t.state === 'completed');
    assert.equal(fs.readFileSync(file,'utf8'), 'checked');
    assert(!fs.existsSync(path.join(workspace, 'approval.txt')));
    assert(!fs.existsSync(path.join(workspace, 'review-beta', 'approval.txt')));
    if (ask) fs.unlinkSync(file);
  };
  const checkMcp = async () => {
    const server = await api(page,'p/agistack.mcp/servers',{
      name:'reports', transport:'stdio', command:python, args:['-I','-B','-u','-c',mcpFixture],
      call_timeout_ms:5000,
    });
    assert.equal(server.tool_count,1);
    const setting = dialog.getByRole('group',{name:'reports',exact:true})
      .getByRole('checkbox',{name:mcpName,exact:true});
    await button(rail,'Connections').click();
    assert(!await setting.isChecked());
    await setting.check();
    await shot('mcp-access');
    await click('Save');
    await close('Confirm and save');
    const authorized = await saved();
    assert.equal(authorized.approval_mode,'auto');
    assert(authorized.tools.includes(mcpName) && !authorized.preapproved.includes(mcpName));
    assert(!(await saved('Reviewer')).tools.includes(mcpName));
    await reply('read sample report');
    const card = transcript.locator('.bot-alert').filter({hasText:'Approval needed'});
    await card.getByText(mcpName,{exact:true}).waitFor();
    await shot('mcp-approval');
    await button(card,'Approve once').click();
    await transcript.getByText('Report returned 84.',{exact:true}).first().waitFor();
    await button(rail,'Connections').click();
    assert(await setting.isChecked());
    await setting.uncheck();
    await click('Save');
    await close('Confirm and save');
    const revoked = await saved();
    assert(!revoked.tools.includes(mcpName));
    assert.deepEqual(revoked.preapproved.sort(),writes);
    await reply('check revoked report');
    await transcript.getByText('Report access is off.',{exact:true}).first().waitFor();
    console.log('MCP stdio, independent selection, approval while automatic, call and revocation verified.');
  };
  const checkOutsideFolder = async () => {
    const agentWorkspace = () => api(page, 'p/agistack.dev-workspace/workspace');
    const initial = await agentWorkspace();
    const external = path.join(path.dirname(fs.realpathSync(workspace)), 'Bot 外部目录');
    fs.mkdirSync(external);
    await edit();
    if (electron) {
      await chooseFolder(null);
      assert(await radio('Automatic').isChecked(), 'Cancelling reset automatic approval');
    }
    await chooseFolder(external);
    assert(await radio('Ask before action').isChecked());
    await shot('permissions-external');
    await radio('Automatic').check();
    await save();
    const changed = await saved();
    assert.equal(changed.workspace,external);
    assert.equal(changed.approval_mode,'auto');
    await edit();
    await dialog.getByText(external,{exact:true}).waitFor();
    assert(await radio('Automatic').isChecked());
    await close('Cancel');
    const task = await reply('write fixture');
    await waitForTask(page, api, t => t.task_id === task && t.state === 'completed');
    assert.equal(fs.readFileSync(path.join(external,'approval.txt'),'utf8'),'checked');
    assert(!fs.existsSync(path.join(workspace,'approval.txt')));
    const after = await agentWorkspace();
    assert.equal(after.current_root,initial.current_root);
    assert.equal(after.revision,initial.revision);
    assert.deepEqual(after.folders,initial.folders);
    console.log('Bot folder outside startup root saved, reopened and written without switching Agent workspace.');
  };
  const testModes = async () => {
    await writeFixture(true);
    const automatic = await saved();
    assert.equal(automatic.approval_mode,'auto');
    assert.deepEqual(automatic.preapproved.sort(),writes);
    assert(!automatic.allow_network);
    await writeFixture(false);
    await checkMcp();
    await checkOutsideFolder();

    await button(app,'Bot settings').click();
    await click('Duplicate');
    await dialog.getByLabel('Bot name').fill('Copy');
    await click('Workspace & permissions');
    await expectDefaults();
    await click('Advanced');
    await dialog.getByLabel('Introduce this Bot after creation').uncheck();
    await close('Create Bot');
    await checkCreated('Copy', false);
    await button(rail,'Coordinator').click();
    await edit();
    await chooseFolder('review-beta');
    assert(await radio('Ask before action').isChecked(), 'Changing workspace must discard automatic approval');
    await save();
    const reset = await saved();
    assert.equal(reset.workspace,stored('review-beta'));
    assert.deepEqual(reset.preapproved,[]);

    // Conversely, removing write permission must invalidate a pending card.
    const pending = await reply('write fixture');
    const approve = transcript.getByRole('button',{name:'Approve once'});
    await approve.waitFor();
    await edit();
    await chooseFolder();
    await radio('Read only').check();
    await shot('permissions-read');
    await save();
    await approve.waitFor({state:'hidden'});
    const revoked = (await snapshot()).tasks.find(t => t.task_id === pending);
    assert.equal(revoked.state,'cancelled');
    assert(!revoked.approval_id && !fs.existsSync(path.join(workspace,'review-beta','approval.txt')));
    const readOnly = await saved();
    assert.equal(readOnly.approval_mode,'read_only');
    assert.equal(readOnly.workspace,stored());
    assert.deepEqual(readOnly.tools.sort(),reads);
    await edit();
    await click('Remove workspace');
    await save();
    const cleared = await saved();
    assert(!cleared.workspace && !cleared.tools.length && !cleared.preapproved.length);
    assert.deepEqual(cleared.targets,automatic.targets);
    console.log('Workspace approval modes, real writes, independent connections, copy and unbinding verified.');
  };
  const checkLegacy = async () => {
    // Start with a grant that cannot be expressed by any approval mode.
    const partial = {name:'Legacy', workspace:'review-beta', tools:['read','write'], preapproved:['write']};
    await api(page,'p/agistack.bot/bots',partial);
    await page.reload();
    await page.getByTestId('open-bot-workspace').click();
    await button(rail,'Legacy').click();
    await button(app,'Bot settings').click();
    await dialog.getByLabel('Bot name').fill('Renamed');
    await click('Workspace & permissions');
    await dialog.getByText('Keep existing settings',{exact:true}).first().waitFor();
    assert.equal(await dialog.getByRole('radio',{checked:true}).count(),0);
    await shot('permissions-legacy');
    await save(false);
    const renamed = await saved('Renamed');
    assert.equal(renamed.approval_mode ?? null, null);
    assert.equal(renamed.workspace, partial.workspace);
    assert.deepEqual(renamed.tools, partial.tools);
    assert.deepEqual(renamed.preapproved, partial.preapproved);
  };
  const checkChinese = async () => {
    await button(rail, 'Reviewer').click();
    await button(app, 'Bot 设置').click();
    await click('工作区与权限');
    assert(await radio('操作前询问').isChecked());
    await chooseFolder('review-beta',true);
    await radio('只读').check();
    assert(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    await shot('permissions-zh');
    await click('取消');
    await close('放弃更改');
    await button(rail, '连接').click();
    await dialog.getByLabel('acp:fixture',{exact:true}).waitFor();
    assert(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    await shot('connections-zh');
    await close('取消');
    await checkCreated('Reviewer',false);
  };
  return {chooseFolder,expectDefaults,checkCreated,connect,testModes,checkLegacy,checkChinese};
};

module.exports.waitForTask = waitForTask;
module.exports.mcpDecisions = mcpDecisions;
