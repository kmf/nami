const http = require('node:http')
const ms = require('ms')

const server = http.createServer((req, res) => {
  if (req.url === '/env') return res.end(Object.entries(process.env).map(([k, v]) => `${k}=${v}\n`).join(''))
  res.end(`Ada's shop, open ${ms('1 day')} ms, uid=${process.getuid()} pid=${process.pid} cwd=${process.cwd()}\n`)
})
server.listen(8080)
process.on('SIGTERM', () => server.close(() => process.exit(0)) && server.closeAllConnections())
