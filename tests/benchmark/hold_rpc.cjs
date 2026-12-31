// Loaded only in the disposable dsh web used by the Linux GUI tests.
// Never record URLs, headers or request data.
const { Server } = require('node:http')
const { appendFileSync, existsSync, writeFileSync } = require('node:fs')
const { join } = require('node:path')
const { setTimeout: sleep } = require('node:timers/promises')

const hold = join(process.env.DSH_HOME, 'hold')
const create = join(process.env.DSH_HOME, 'hold-create')
const mux = join(process.env.DSH_HOME, 'count-mux')
const dropMux = join(process.env.DSH_HOME, 'drop-mux')
const holdMux = join(process.env.DSH_HOME, 'hold-mux')
const rejectMux = join(process.env.DSH_HOME, 'reject-mux')
const pages = join(process.env.DSH_HOME, 'count-page')
const holdPage = join(process.env.DSH_HOME, 'hold-page')
let armed = false
const emit = Server.prototype.emit
Server.prototype.emit = function (event, ...args) {
    const [req, res] = args
    if (event === 'upgrade' && req.url === '/api/remote.mux' && existsSync(mux)) {
        appendFileSync(mux, '+')
        if (existsSync(rejectMux)) {
            res.destroy()
            return true
        }
        // Arm just the next socket. A session opened after the interaction
        // handshake must not also be killed by the same trigger.
        if (!armed && existsSync(dropMux)) {
            armed = true
            const drop = async () => {
                while (existsSync(dropMux) && !res.destroyed) await sleep(20)
                armed = false
                res.destroy()
            }
            drop()
        }
        if (existsSync(holdMux)) {
            const resume = async () => {
                while (existsSync(holdMux) && !res.destroyed) await sleep(20)
                if (!res.destroyed) emit.call(this, event, ...args)
            }
            resume()
            return true
        }
    }
    if (event === 'request' && req.method === 'POST' &&
        req.url === '/api/session/page' && existsSync(pages)) {
        appendFileSync(pages, '+')
        if (existsSync(holdPage)) {
            const resume = async () => {
                while (existsSync(holdPage)) await sleep(20)
                emit.call(this, event, ...args)
            }
            resume()
            return true
        }
    }
    if (event !== 'request' || req.method !== 'POST' ||
        !['/api/session/create', '/api/session/prompt', '/api/permissionPresets/set'].includes(req.url)) {
        return emit.call(this, event, ...args)
    }
    const gate = req.url === '/api/session/create' ? create : hold
    if (!existsSync(gate)) return emit.call(this, event, ...args)
    writeFileSync(gate + '.waiting', req.url)
    const resume = async () => {
        while (existsSync(gate)) await sleep(20)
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
