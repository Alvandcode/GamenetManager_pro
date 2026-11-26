/* Gamenet Manager Pro - Tauri IPC bridge (replaces Electron preload.js)
 *
 * The renderer code (6k+ lines) talks to exactly one API surface:
 * window.gamenet.*. On Electron that surface was built by preload.js over
 * ipcRenderer. On Tauri the same surface is built here over
 * window.__TAURI__.core.invoke, so NOT A SINGLE LINE of app/UI code has to
 * change. Load this file FIRST in <head> (before flags.js/app modules),
 * exactly like inline-actions.js.
 *
 * Method parity with preload.js:
 *   backup.write(name, data) / backup.read(name?)
 *   paths()
 *   device.fingerprint() / device.fingerprintLegacy()
 *   license.checkClock(now)
 *   openExternal(url)
 *   sms.send(opts)
 *   agent.request(ip, path, token)
 *   pos.charge(opts)
 *   secret.encrypt(plain) / secret.decrypt(stored)
 *   versions { electron, chrome, node }
 */
(function () {
  'use strict';
  function tauri() {
    return window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
  }
  /* Queue early calls until the Tauri global exists (withGlobalTauri injects
   * it slightly after document start in some builds). */
  var _queue = [];
  var _ready = false;
  function inv(cmd, args) {
    var api = tauri();
    if (api) return api(cmd, args || {});
    return new Promise(function (resolve, reject) {
      _queue.push({ cmd: cmd, args: args || {}, resolve: resolve, reject: reject });
    });
  }
  function _flush() {
    if (_ready) return;
    _ready = true;
    var q = _queue.splice(0);
    for (var i = 0; i < q.length; i++) {
      try {
        tauri()(q[i].cmd, q[i].args).then(q[i].resolve, q[i].reject);
      } catch (e) { q[i].reject(e); }
    }
  }
  if (tauri()) _flush();
  else document.addEventListener('DOMContentLoaded', function () { _flush(); });

  var ua = navigator.userAgent || '';
  var chromeMatch = ua.match(/Edg\/([\d.]+)/) || ua.match(/Chrome\/([\d.]+)/);

  window.gamenet = {
    isElectron: false,
    isTauri: true,
    versions: {
      /* Electron-only keys stay readable so the About page never breaks. */
      electron: '— (Tauri)',
      chrome: chromeMatch ? chromeMatch[1] : '—',
      node: '—',
    },
    backup: {
      write: function (name, data) { return inv('backup_write', { name: name, data: data }); },
      read: function (name) { return inv('backup_read', { name: name == null ? null : name }); },
    },
    paths: function () { return inv('get_paths'); },
    device: {
      fingerprint: function () { return inv('device_fingerprint'); },
      fingerprintLegacy: function () { return inv('device_fingerprint_legacy'); },
    },
    license: {
      checkClock: function (now) { return inv('license_clock', { nowValue: now }); },
    },
    openExternal: function (url) { return inv('open_external', { url: url }); },
    sms: {
      send: function (opts) { return inv('sms_send', { opts: opts || {} }); },
    },
    agent: {
      request: function (ip, path, token) { return inv('agent_request', { ip: ip, path: path, token: token }); },
    },
    pos: {
      charge: function (opts) { return inv('pos_request', { opts: opts || {} }); },
    },
    secret: {
      encrypt: function (plain) { return inv('secret_encrypt', { plain: plain }); },
      decrypt: function (stored) { return inv('secret_decrypt', { stored: stored }); },
    },
  };
})();
