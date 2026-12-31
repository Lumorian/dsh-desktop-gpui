// Loaded only in the disposable dsh web used by the Linux GUI tests.
// Never record URLs, headers or request data.
const { Server } = require('node:http')
const { appendFileSync, existsSync, writeFileSync } = require('node:fs')
const { join } = require('node:path')
const { setTimeout: sleep } = require('node:timers/promises')

const hold = join(process.env.DSH_HOME, 'hold')
const mux = join(process.env.DSH_HOME, 'count-mux')
const emit = Server.prototype.emit
Server.prototype.emit = function (event, ...args) {
    const [req, res] = args
    if (event === 'upgrade' && req.url === '/api/remote.mux' && existsSync(mux)) {
        appendFileSync(mux, '+')
    }
    if (event !== 'request' || req.method !== 'POST' ||
        !['/api/session/prompt', '/api/permissionPresets/set'].includes(req.url) ||
        !existsSync(hold)) {
        return emit.call(this, event, ...args)
    }
    writeFileSync(hold + '.waiting', req.url)
    const resume = async () => {
        while (existsSync(hold)) await sleep(20)
        if (req.url === '/api/permissionPresets/set') {
            req.resume()
            res.writeHead(409).end()
        } else {
            emit.call(this, event, ...args)
        }
    }
    resume()
    return true
}
