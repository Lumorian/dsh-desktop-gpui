// Loopback Harness for test_sidebar.py. Each gate stays closed until a real
// client event or an explicit command from the driver, independent of timing.
const http = require('node:http');
const { randomUUID } = require('node:crypto');
const readline = require('node:readline');
const { WebSocketServer } = require('../../packaging/node_modules/ws');
const report = value => console.log(JSON.stringify(value));
const scenario = process.argv[2];
const folder = {workspaceId:'w', defaultEnvironmentId:'e', title:'Workspace', sessionIds:['1','2','3']};
const other = {workspaceId:'y', defaultEnvironmentId:'other', title:'Other', sessionIds:[]};
const env = (paths, stamp, environmentId = 'e') => ({
    environmentId, resources:paths.map(path => ({kind:'dir', path})),
    updatedAt:new Date(stamp * 1000).toISOString(),
});
const initial = env(['/A','/B','/C'], 2);
let second = env(['/D','/E','/F'], 2, 'other');
function snapshot(environment) {
    if (scenario === 'default-new') return {items:[], environments:[]};
    if (scenario === 'default-delete') return {items:[other, folder], environments:[second, environment]};
    if (scenario === 'default') {
        const first = {workspaceId:'z', defaultEnvironmentId:'third', title:'First', sessionIds:[]};
        return {items:[first, other, folder], environments:[env(['/G'], 2, 'third'), second, environment]};
    }
    return scenario.startsWith('cross')
        ? {items:[folder, other], environments:[environment, second]}
        : {items:[folder], environments:[environment]};
}
let current = initial;
let blockLogin = scenario === 'search';
let checkCancellation = true;
let release, workspace, end, events, search, ack, resume, confirm, disconnect;
let paused = false;
let barrier = false;
let running = false;
let title = 'Beta';
const token = randomUUID();
const peers = new Map();

// Both streams share one ordered socket. The catalog request proves the UI
// consumed the preceding workspace frame before the driver unblocks a write.
function mark() {
    barrier = true;
    events({type:'emit', event:'permission-presets/catalog-changed'});
}

const server = http.createServer(async (req, res) => {
    if (req.url.startsWith('/connect?')) {
        const params = new URL(req.url, 'http://localhost').searchParams;
        if (params.get('token') !== token) return res.writeHead(403).end();
        const mode = params.get('interactions');
        if (blockLogin && mode === 'none') {
            blockLogin = false;
            report('login');
            res.on('close', () => report('login cancelled'));
            return;
        }
        const cookie = 'peer=' + randomUUID();
        peers.set(cookie, {mode, login:performance.now()});
        // The deadline includes login. Spend part of it before opening the mux.
        if (scenario === 'heartbeat' && mode === 'none')
            await new Promise(resolve => setTimeout(resolve, 2600));
        res.writeHead(302, {'set-cookie':cookie + '; Path=/', location:'/'}).end();
        return;
    }
    if (req.method !== 'POST' || !peers.has(req.headers.cookie)) return res.writeHead(404).end();
    let body = '';
    for await (const chunk of req) body += chunk;
    const {rpcId, method, payload} = JSON.parse(body);
    const reply = value => res.end(JSON.stringify({type:'server-response', rpcId, result:{ok:true, value}}));
    const reject = message => res.end(JSON.stringify({type:'server-response', rpcId,
        result:{ok:false, error:{message}}}));
    if (method === 'session/list') {
        if (scenario === 'default-new') {
            if (!release) report('listed'); // Ignore refresh after creating the session.
            return reply({items:[]});
        }
        // Two local cwd matches render references for the snippet pixel test.
        // Alpha has no local match and can only appear via searchStream.
        const row = (sessionId, title, cwd) => ({sessionId, cwd, projections:{values:{title}}});
        reply({items:[{...row('1','Alpha'), running}, row('2',title,'abc initial'), row('3','Delta','abc updated')]});
    } else if (method === 'models/catalog') {
        reply({default:{provider:'test', model:'test'}});
    } else if (method === 'session/create') {
        report({create:payload.args.request.workspaceId});
        if (scenario === 'cross-late-reject') return reject('Chat unavailable');
        reply({sessionId:'created'});
    } else if (method === 'session/prompt') {
        const {sessionId, content} = payload.args.request;
        report({sessionId, content});
        reply({accepted:true});
    } else if (method === 'permissionPresets/catalog' && barrier) {
        barrier = false;
        report('applied');
        reply({});
    } else if (method === 'workspace/initializeDefault' && scenario === 'default-failure') {
        release = () => reject('Failed');
        report('blocked');
    } else if (method === 'workspace/initializeDefault' && (scenario === 'queue' || scenario.startsWith('default'))) {
        const workspace = scenario === 'default-new' ? {...folder, sessionIds:[]} : folder;
        release = () => reply(scenario === 'queue' ? {} : {workspace});
        report('blocked');
    } else if (method === 'workspace/updateEnvironment') {
        const {resources, environmentId} = payload.args.request;
        const paths = resources.map(d => d.path);
        report(paths);
        const saved = env(paths, 4, environmentId);
        const commit = () => {
            current = saved;
            reply({environment:saved}); // Deliberately withhold the follow echo.
        };
        if (scenario === 'cross-late-reject' && paths.length === 2) {
            ack = () => reject(environmentId === 'other' ? 'Y requires three folders' : 'X cannot remove C');
        } else if (environmentId === 'other') {
            if (scenario === 'cross-reject') return reject('Environment Y no longer exists');
            second = saved;
            reply({environment:saved});
        } else if (scenario === 'reject' && paths[0] === '/A') {
            reject('Choose another main directory');
        } else if (scenario === 'malformed' && current === initial) {
            current = saved;
            res.end(JSON.stringify({type:'server-response', rpcId, result:{value:{environment:saved}}}));
        } else if (scenario === 'lost' && current === initial) {
            current = saved;
            res.destroy(); // Drop the HTTP receipt after committing the write.
        } else if (scenario === 'later' && !ack) {
            current = saved; // A later change can follow before the HTTP reply.
            workspace({type:'environment', environment:current});
            ack = () => reply({environment:saved});
        } else if (scenario === 'inflight' && !ack) {
            ack = commit;
        } else commit();
    } else reply({});
});

const mux = new WebSocketServer({server, path:'/api/remote.mux',
    verifyClient:({req}) => peers.has(req.headers.cookie)});
mux.on('connection', (socket, req) => {
    const cookie = req.headers.cookie;
    const {mode, login} = peers.get(cookie);
    const passive = mode === 'none';
    if (passive) peers.delete(cookie); // Each passive mux needs its own login.
    socket.on('error', () => {}); // Cancelled peers shut down the raw socket.
    socket.on('message', data => {
        const {endpoint, streamId, payload} = JSON.parse(data);
        const item = value => socket.send(JSON.stringify({type:'item', streamId, value}));
        if (endpoint === '$events') {
            events = item;
            disconnect = () => socket.terminate();
            item({type:'ready', clientId:'test'});
        } else if (endpoint === 'workspace/follow') {
            const baseline = () => item({type:'baseline', value:snapshot(current)});
            if (streamId === 'snapshot') {
                // Capture at request time so tests can release a stale read.
                const captured = snapshot(current);
                confirm = (value = captured) => item({type:'baseline', value});
                report(passive ? 'snapshot' : 'snapshot used active login');
                if (scenario === 'cross-reject') socket.once('close', () => report('snapshot closed'));
                if (scenario === 'heartbeat') {
                    let lastPong = 0;
                    const timer = setInterval(() => socket.ping(), 1000);
                    socket.on('pong', () => lastPong = performance.now() - login);
                    socket.once('close', () => {
                        clearInterval(timer);
                        report({closed:performance.now() - login, lastPong});
                    });
                }
                return;
            }
            const reconnect = !!workspace;
            workspace = item;
            end = () => socket.send(JSON.stringify({type:'end', streamId}));
            if (paused || scenario === 'default-new') resume = baseline;
            else baseline();
            if (reconnect) mark();
            else report('ready');
        } else if (endpoint === 'session/searchStream') {
            const request = payload.args.request;
            report(request);
            if (request.query === 'z') {
                item({type:'done', available:true, complete:true, hasMore:false});
            } else if ((request.query === 'ab' && checkCancellation) || request.seen) {
                checkCancellation = false;
                socket.once('close', () => report('stream cancelled'));
            } else {
                search = item;
            }
        }
    });
});

readline.createInterface({input:process.stdin}).on('line', cmd => {
    if (cmd === 'release') release();
    if (cmd === 'baseline') resume();
    if (cmd === 'ack') ack();
    if (cmd === 'confirm') confirm();
    if (cmd === 'invalid') confirm({items:[folder], environments:[]});
    if (cmd === 'mismatch') confirm(snapshot({...current, environmentId:'wrong'}));
    if (cmd === 'empty') confirm(snapshot({...current, resources:[]}));
    if (cmd === 'missing') confirm({items:[], environments:[]});
    if (cmd === 'missing-x') confirm({items:[other], environments:[second]});
    if (cmd === 'update-y') {
        second = env(['/D','/E'], 3, 'other');
        workspace({type:'environment', environment:second});
        mark();
    }
    if (cmd === 'missing-y') confirm({items:[folder], environments:[current]});
    if (cmd === 'changed-y') {
        second = env(['/D'], 4, 'other');
        confirm(snapshot(current));
    }
    if (cmd === 'confirm-new') {
        second = env(['/D','/E'], 3, 'other');
        confirm({items:[folder, other], environments:[current, second]});
    }
    if (cmd === 'introduce-y') {
        // The subsequent removal of /F has not caught up on this stream.
        workspace({type:'environment', environment:env(['/D','/E','/F'], 2, 'other')});
        workspace({type:'upsert', workspace:other});
    }
    if (cmd === 'drop') {
        workspace = undefined;
        disconnect();
    }
    if (cmd === 'disconnect') end();
    if (cmd === 'offline') {
        paused = true; // Hold the next subscription's baseline.
        end();
    }
    if (cmd === 'resume') {
        resume();
        paused = false;
        mark();
    }
    if (cmd === 'replace') {
        workspace({type:'replace', value:snapshot(initial)});
    }
    if (['concurrent','same-y','remove-f'].includes(cmd)) {
        if (cmd === 'remove-f') second = env(['/D','/E'], 3, 'other');
        current = env(['/B','/A','/Z'], 5); // Visible only to a new snapshot.
        workspace({type:'environment', environment:env(['/A','/B','/C'], 3)});
        if (cmd === 'concurrent') mark();
    }
    if (cmd === 'late') {
        workspace({type:'upsert', workspace:folder});
        workspace({type:'environment', environment:current});
        // Render a marker after both stale frames, even if one gets its own frame.
        workspace({type:'upsert', workspace:{...folder, title:'Delayed'}});
        mark();
    }
    if (cmd === 'delete') {
        workspace({type:'environmentRemoved', environmentId:'e'});
        workspace({type:'remove', workspaceId:'w'});
        mark();
    }
    if (cmd === 'delete-default') {
        workspace({type:'order', workspaceIds:['y']});
        workspace({type:'remove', workspaceId:'w'});
        workspace({type:'environmentRemoved', environmentId:'e'});
        mark();
    }
    if (['remove','rollback','equal','previous'].includes(cmd)) {
        const stamp = {remove:5, rollback:1, equal:2, previous:3}[cmd];
        current = cmd === 'previous' ? env(['/A','/B','/C'], stamp) : env(['/A','/B'], stamp);
        workspace({type:'environment', environment:current});
        mark();
    }
    if (cmd === 'archive' || cmd === 'restore')
        workspace({type:'archived', archivedSessionIds:cmd === 'archive' ? ['1'] : []});
    if (cmd === 'refresh' || cmd === 'rename') {
        if (cmd === 'rename') title = 'Gamma';
        else running = true;
        events({type:'emit', event:'api-session/added'});
    }
    if (cmd === 'initial' || cmd === 'updated') {
        search({type:'matches', items:[{sessionId:'1', snippet:'abc ' + cmd}]});
        search({type:'done', available:true, hasMore:true, complete:cmd === 'updated',
                progress:{state:cmd === 'updated' ? 'settled' : 'indexing'}});
    }
});
server.listen(0, '127.0.0.1', () => report({port:server.address().port, token}));
