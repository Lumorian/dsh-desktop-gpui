// Loaded only in shared_host.py's disposable dsh web. Let the test wait for a
// real write to arrive before relaunching the desktop. Never log request data.
const { Server } = require('node:http')
const { existsSync, writeFileSync } = require('node:fs')
const { join } = require('node:path')
const { setTimeout: sleep } = require('node:timers/promises')

const hold = join(process.env.DSH_HOME, 'hold')
const emit = Server.prototype.emit
Server.prototype.emit = function (event, ...args) {
    const [req, res] = args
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
