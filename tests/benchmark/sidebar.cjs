// Loopback Harness for test_sidebar.py. Each gate stays closed until a real
// client event or an explicit command from the driver, independent of timing.
const http = require('node:http');
const readline = require('node:readline');
const { WebSocketServer } = require('../../packaging/node_modules/ws');
const report = value => console.log(JSON.stringify(value));
const scenario = process.argv[2];
const folder = {workspaceId:'w', defaultEnvironmentId:'e', title:'Workspace', sessionIds:['1','2','3']};
const env = (paths, stamp) => ({
    environmentId:'e', resources:paths.map(path => ({kind:'dir', path})),
    updatedAt:new Date(stamp * 1000).toISOString(),
});
const initial = env(['/A','/B','/C'], 2);
const snapshot = environment => ({items:[folder], environments:[environment]});
let current = initial;
let blockLogin = scenario === 'search';
let checkCancellation = true;
let release, workspace, end, events, search, ack, resume;
let paused = false;
let barrier = false;
let refreshing = false;
let title = 'Beta';

// Both streams share one ordered socket. The catalog request proves the UI
// consumed the preceding workspace frame before the driver unblocks a write.
function mark() {
    barrier = true;
    events({type:'emit', event:'permission-presets/catalog-changed'});
}

const server = http.createServer(async (req, res) => {
    if (req.url.startsWith('/connect?')) {
        if (blockLogin && req.url.includes('interactions=none')) {
            blockLogin = false;
            report('login');
            res.on('close', () => report('login cancelled'));
            return;
        }
        res.writeHead(302, {'set-cookie':'test=local; Path=/', location:'/'}).end();
        return;
    }
    if (req.method !== 'POST') return res.writeHead(404).end();
    let body = '';
    for await (const chunk of req) body += chunk;
    const {rpcId, method, payload} = JSON.parse(body);
    const reply = value => res.end(JSON.stringify({type:'server-response', rpcId, result:{ok:true, value}}));
    if (method === 'session/list') {
        // Two local cwd matches render references for the snippet pixel test.
        // Alpha has no local match and can only appear via searchStream.
        const row = (sessionId, title, cwd) => ({sessionId, cwd, projections:{values:{title}}});
        reply({items:[row('1','Alpha'), row('2',title,'abc initial'), row('3','Delta','abc updated')]});
        if (refreshing) {
            refreshing = false;
            report('refreshed');
        }
    } else if (method === 'permissionPresets/catalog' && barrier) {
        barrier = false;
        report('applied');
        reply({});
    } else if (method === 'workspace/initializeDefault' && scenario === 'queue') {
        release = () => reply({});
        report('blocked');
    } else if (method === 'workspace/updateEnvironment') {
        const paths = payload.args.request.resources.map(d => d.path);
        report(paths);
        const saved = env(paths, 4);
        const commit = () => {
            current = saved;
            reply({environment:saved}); // Deliberately withhold the follow echo.
        };
        if (scenario === 'later' && !ack) {
            current = saved; // A later change can follow before the HTTP reply.
            workspace({type:'environment', environment:current});
            ack = () => reply({environment:saved});
        } else if (scenario === 'inflight' && !ack) {
            ack = commit;
        } else commit();
    } else reply({});
});

const mux = new WebSocketServer({server, path:'/api/remote.mux'});
mux.on('connection', socket => {
    socket.on('error', () => {}); // Cancelled peers shut down the raw socket.
    socket.on('message', data => {
        const {endpoint, streamId, payload} = JSON.parse(data);
        const item = value => socket.send(JSON.stringify({type:'item', streamId, value}));
        if (endpoint === '$events') {
            events = item;
            item({type:'ready', clientId:'test'});
        } else if (endpoint === 'workspace/follow') {
            const baseline = () => item({type:'baseline', value:snapshot(current)});
            if (streamId === 'snapshot') {
                baseline();
                report('snapshot');
                return;
            }
            const reconnect = !!workspace;
            workspace = item;
            end = () => socket.send(JSON.stringify({type:'end', streamId}));
            if (paused) resume = baseline;
            else baseline();
            if (reconnect) mark();
            else report('ready');
        } else if (endpoint === 'session/searchStream') {
            const request = payload.args.request;
            report(request);
            if ((request.query === 'ab' && checkCancellation) || request.seen) {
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
    if (cmd === 'ack') ack();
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
        else refreshing = true;
        events({type:'emit', event:'api-session/added'});
    }
    if (cmd === 'initial' || cmd === 'updated') {
        search({type:'matches', items:[{sessionId:'1', snippet:'abc ' + cmd}]});
        search({type:'done', available:true, hasMore:true, complete:cmd === 'updated',
                progress:{state:cmd === 'updated' ? 'settled' : 'indexing'}});
    }
});
server.listen(0, '127.0.0.1', () => report(server.address().port));
