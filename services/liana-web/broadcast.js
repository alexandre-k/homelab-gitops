// POST /node/broadcast for Liana in the browser (web/core/src/cbf.rs): the body is a raw
// transaction in hex. Sends it to bitcoind's sendrawtransaction with credentials that stay on
// the server, answers 200 with the txid, or 400 with bitcoind's error message.
// The JSON-RPC request is built here; nothing from the client reaches bitcoind but the hex.

const MAX_HEX = 2 * 400000; // a standard transaction is at most 400 000 bytes (100 kvB)

async function broadcast(r) {
    if (r.method !== 'POST') {
        r.headersOut['Allow'] = 'POST';
        r.return(405, 'method not allowed\n');
        return;
    }
    const hex = (r.requestText || '').trim();
    if (hex.length === 0 || hex.length > MAX_HEX || hex.length % 2 !== 0 || !/^[0-9a-fA-F]+$/.test(hex)) {
        r.headersOut['Content-Type'] = 'text/plain';
        r.return(400, 'the body must be a raw transaction in hex\n');
        return;
    }
    const body = JSON.stringify({
        jsonrpc: '1.0',
        id: 'liana-web',
        method: 'sendrawtransaction',
        params: [hex],
    });
    const res = await r.subrequest('/_bitcoind_rpc', { method: 'POST', body: body });
    r.headersOut['Content-Type'] = 'text/plain';
    if (res.status === 401 || res.status === 403) {
        r.error('liana-web broadcast: bitcoind refused the proxy credentials (' + res.status + ')');
        r.return(502, 'the node refused the broadcast proxy\n');
        return;
    }
    let out;
    try {
        out = JSON.parse(res.responseText);
    } catch (e) {
        r.return(502, 'no answer from the node\n');
        return;
    }
    if (out.error) {
        r.return(400, String(out.error.message || 'rejected by the node') + '\n');
        return;
    }
    r.return(200, String(out.result));
}

function rpc_auth(r) {
    const user = process.env.RPC_USER || '';
    const password = process.env.RPC_PASSWORD || '';
    return 'Basic ' + Buffer.from(user + ':' + password).toString('base64');
}

export default { broadcast, rpc_auth };
