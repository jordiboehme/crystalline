// One question to the network, asked inside a runner. Prints one line: `ok`,
// the status the proxy refused with, or the error.
//
//   probe.mjs connect <host:port> [host header]   a tunnel through the proxy,
//                                                 then TLS with a checked
//                                                 certificate
//   probe.mjs get <url>                           a plain GET through the proxy
//   probe.mjs direct <address:port>               TCP without the proxy
//   probe.mjs dns <name>                          a lookup without the proxy
import dns from 'node:dns';
import http from 'node:http';
import net from 'node:net';
import tls from 'node:tls';

const [mode, target, hostHeader = target] = process.argv.slice(2);

const say = (line) => {
  console.log(line);
  process.exit(0);
};
const fail = (error) => say(error.code ?? error.message);
setTimeout(() => say('timeout'), 15_000);

const split = (address) => {
  const at = address.lastIndexOf(':');
  return { host: address.slice(0, at), port: Number(address.slice(at + 1)) };
};
const viaProxy = (options) => {
  const { hostname, port } = new URL(process.env.HTTPS_PROXY);
  return http.request({ host: hostname, port, agent: false, ...options }).on('error', fail);
};

switch (mode) {
  case 'connect':
    viaProxy({ method: 'CONNECT', path: target, headers: { host: hostHeader } })
      .on('connect', (response, socket) => {
        if (response.statusCode !== 200) say(String(response.statusCode));
        tls
          .connect({ socket, servername: split(target).host }, () => say('ok'))
          .on('error', fail);
      })
      .end();
    break;
  case 'get':
    viaProxy({ path: target, headers: { host: new URL(target).host } })
      .on('response', (response) => say(response.statusCode === 200 ? 'ok' : String(response.statusCode)))
      .end();
    break;
  case 'direct':
    net.connect(split(target), () => say('ok')).on('error', fail);
    break;
  case 'dns':
    dns.lookup(target, (error) => (error ? fail(error) : say('ok')));
    break;
  default:
    console.error('usage: probe.mjs <connect|get|direct|dns> <target> [host header]');
    process.exit(2);
}
