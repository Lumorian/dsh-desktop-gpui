// Loopback Harness for test_sidebar.py. Each gate stays closed until a real
// client event or an explicit command from the driver, independent of timing.
const http = require('node:http');
const readline = require('node:readline');
const { WebSocketServer } = require('../../packaging/node_modules/ws');
const report = value => console.log(JSON.stringify(value));
const scenario = process.argv[2];
const folder = {workspaceId:'w', defaultEnvironmentId:'e', title:'Workspace', sessionIds:['1','2']};
const env = paths => ({environmentId:'e', resources:paths.map(path => ({kind:'dir', path}))});
let blockLogin = scenario === 'search';
let release, workspace, events, search;
let title = 'Beta';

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
        const row = (sessionId, title) => ({sessionId, projections:{values:{title}}});
        reply({items:[row('1','Alpha'), row('2',title)]});
    } else if (method === 'workspace/initializeDefault' && scenario === 'queue') {
        release = () => reply({});
        report('blocked');
    } else if (method === 'workspace/updateEnvironment') {
        const environment = payload.args.request;
        report(environment.resources.map(d => d.path));
        reply({environment}); // Deliberately withhold the follow echo.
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
            workspace = item;
            item({type:'baseline', value:{items:[folder], environments:[env(['/A','/B','/C'])]}});
            report('ready');
        } else if (endpoint === 'session/searchStream') {
            const request = payload.args.request;
            report(request);
            if (request.query === 'ab' || request.seen) {
                socket.once('close', () => report('stream cancelled'));
            } else {
                search = item;
            }
        }
    });
});

readline.createInterface({input:process.stdin}).on('line', cmd => {
    if (cmd === 'release') release();
    if (cmd === 'remove') workspace({type:'environment', environment:env(['/A','/B'])});
    if (cmd === 'archive' || cmd === 'restore')
        workspace({type:'archived', archivedSessionIds:cmd === 'archive' ? ['1'] : []});
    if (cmd === 'refresh' || cmd === 'rename') {
        if (cmd === 'rename') title = 'Gamma';
        events({type:'emit', event:'api-session/added'});
    }
    if (cmd === 'initial' || cmd === 'updated') {
        search({type:'matches', items:[{sessionId:'1', snippet:'abc ' + cmd}]});
        search({type:'done', available:true, hasMore:true, complete:cmd === 'updated',
                progress:{state:cmd === 'updated' ? 'settled' : 'indexing'}});
    }
});
server.listen(0, '127.0.0.1', () => report(server.address().port));
