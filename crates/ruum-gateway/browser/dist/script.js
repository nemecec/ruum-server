// Built from crates/ruum-gateway/browser/src/script.js by build.mjs. Do not edit by hand.
(function (cfg) {
  "use strict";

  var GUARD = "__ruum_telemetry_v1__";
  if (typeof window === "undefined" || window[GUARD]) {
    return;
  }
  try {
    Object.defineProperty(window, GUARD, { value: true });
  } catch (_) {
    window[GUARD] = true;
  }

  cfg = cfg && typeof cfg === "object" ? cfg : {};
  var mode = cfg.mode === "full" ? "full" : "privacy";
  var widgetEnabled = cfg.widget === true;
  var widgetPosition =
    typeof cfg.widgetPosition === "string" ? cfg.widgetPosition : "bottom_right";
  var reportUrl = typeof cfg.reportUrl === "string" ? cfg.reportUrl : "";

  var ENDPOINT = "/.ruum/v1/telemetry";
  var MAX_EVENTS = 50;
  var MAX_BYTES = 65536;
  var FLUSH_MS = 2000;
  var MAX_ROUTE = 500;
  var MAX_MESSAGE = 2000;
  var MAX_STACK = 8000;
  var origFetch =
    typeof window.fetch === "function" ? window.fetch.bind(window) : null;

  // A value longer than its limit goes as a whole: a cut value could keep the first part of a
  // secret, which the core's exact matcher no longer finds.
  var DROPPED = "[dropped: too long]";

  function truncate(s, max) {
    if (typeof s !== "string") {
      return "";
    }
    return s.length > max ? DROPPED : s;
  }

  function utf8Length(s) {
    if (typeof TextEncoder !== "undefined") {
      return new TextEncoder().encode(s).length;
    }
    var n = 0;
    for (var i = 0; i < s.length; i++) {
      var c = s.charCodeAt(i);
      if (c < 0x80) n += 1;
      else if (c < 0x800) n += 2;
      else if (c >= 0xd800 && c <= 0xdbff) {
        n += 4;
        i++;
      } else n += 3;
    }
    return n;
  }

  function stripPath(raw) {
    if (typeof raw !== "string") {
      return "/";
    }
    var cut = raw.search(/[?#]/);
    var clean = cut === -1 ? raw : raw.slice(0, cut);
    if (!clean) {
      clean = "/";
    }
    return truncate(clean, MAX_ROUTE);
  }

  function currentRoute() {
    try {
      return stripPath(window.location ? window.location.pathname : "/");
    } catch (_) {
      return "/";
    }
  }

  function stripUrl(raw) {
    if (typeof raw !== "string" || !raw) {
      return "";
    }
    // Preserve trailing :line or :line:col in stack frames while removing query and fragment.
    var lineCol = "";
    var match = raw.match(/(:\d+(?::\d+)?)$/);
    var base = raw;
    if (match) {
      lineCol = match[1];
      base = raw.slice(0, raw.length - lineCol.length);
    }
    // Keep the `?` or `#` itself: the core then still finds an app secret with one inside.
    var cut = base.search(/[?#]/);
    var clean = cut === -1 ? base : base.slice(0, cut + 1);
    return clean + lineCol;
  }

  // A query string or fragment of any reference: a URL, a path, a relative or bare one
  // (`?token=..`, `foo?token=..`, `#private`). A trailing `?` (`Why?`) is kept.
  function hasQueryOrFragment(token) {
    var i = token.search(/[?#]/);
    return i !== -1 && i + 1 < token.length;
  }

  function stripText(raw, maxLen) {
    if (typeof raw !== "string") {
      return "";
    }
    // The value of a Cookie or Set-Cookie header, whatever the cookie names are.
    var out = raw.replace(/(cookies?["' \t]*[:=])[^\r\n]*/gi, "$1 [redacted-cookie]");
    out = out
      .split(/([\s"'<>(),;]+)/)
      .map(function (tok) {
        return tok.indexOf("://") !== -1 || hasQueryOrFragment(tok) ? stripUrl(tok) : tok;
      })
      .join("");
    out = out.replace(/\b(?:\d{1,3}\.){3}\d{1,3}\b/g, "[redacted-ip]");
    return truncate(out, maxLen);
  }

  function readTraceId() {
    try {
      if (typeof document === "undefined") {
        return undefined;
      }
      var el = document.querySelector('meta[name="traceparent"]');
      var content = el && el.getAttribute("content");
      if (!content) {
        return undefined;
      }
      var m = content
        .trim()
        .match(/^00-([0-9a-f]{32})-[0-9a-f]{16}-[0-9a-f]{2}$/);
      if (m && m[1] !== "00000000000000000000000000000000") {
        return m[1];
      }
    } catch (_) {}
    return undefined;
  }

  function isReservedPath(urlStr) {
    try {
      var u = new URL(urlStr, window.location.origin);
      return u.origin === window.location.origin && (u.pathname === "/.ruum" || u.pathname.indexOf("/.ruum/") === 0);
    } catch (_) {
      return typeof urlStr === "string" && urlStr.indexOf("/.ruum/") === 0;
    }
  }

  // ------------------------------------------------------------------ queue & transport
  var queue = [];
  var timer = null;

  function sendPayload(payload) {
    if (utf8Length(payload) > MAX_BYTES) {
      return;
    }
    try {
      if (typeof navigator !== "undefined" && typeof navigator.sendBeacon === "function") {
        var blob = new Blob([payload], { type: "text/plain;charset=UTF-8" });
        if (navigator.sendBeacon(ENDPOINT, blob)) {
          return;
        }
      }
    } catch (_) {}
    if (origFetch) {
      try {
        origFetch(ENDPOINT, {
          method: "POST",
          headers: { "Content-Type": "text/plain;charset=UTF-8" },
          body: payload,
          keepalive: true,
          credentials: "same-origin",
        }).catch(function () {});
      } catch (_) {}
    }
  }

  function flush() {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    if (queue.length === 0) {
      return;
    }
    var pending = queue;
    queue = [];
    var chunk = [];
    for (var i = 0; i < pending.length; i++) {
      var ev = pending[i];
      chunk.push(ev);
      var serialized = JSON.stringify({ events: chunk });
      if (chunk.length > MAX_EVENTS || utf8Length(serialized) > MAX_BYTES) {
        chunk.pop();
        if (chunk.length > 0) {
          sendPayload(JSON.stringify({ events: chunk }));
          chunk = [];
        }
        var single = JSON.stringify({ events: [ev] });
        if (utf8Length(single) <= MAX_BYTES) {
          chunk.push(ev);
        }
      }
    }
    if (chunk.length > 0) {
      sendPayload(JSON.stringify({ events: chunk }));
    }
  }

  function enqueue(ev) {
    if (!ev || typeof ev.kind !== "string") {
      return;
    }
    ev.at = new Date().toISOString();
    ev.route = currentRoute();
    var tid = readTraceId();
    if (tid) {
      ev.trace_id = tid;
    }
    queue.push(ev);
    if (queue.length >= MAX_EVENTS) {
      flush();
    } else if (timer === null) {
      timer = setTimeout(flush, FLUSH_MS);
    }
  }

  // ------------------------------------------------------------------ errors (privacy & full)
  window.addEventListener("error", function (ev) {
    try {
      var msg =
        (ev && ev.message) ||
        (ev && ev.error && ev.error.message) ||
        "Script error";
      var stack = "";
      if (ev && ev.error && typeof ev.error.stack === "string") {
        stack = stripText(ev.error.stack, MAX_STACK);
      } else if (ev && typeof ev.filename === "string" && ev.filename) {
        stack = stripUrl(ev.filename);
        if (typeof ev.lineno === "number") {
          stack += ":" + ev.lineno;
          if (typeof ev.colno === "number") {
            stack += ":" + ev.colno;
          }
        }
        stack = truncate(stack, MAX_STACK);
      }
      var item = {
        kind: "error",
        message: stripText(String(msg), MAX_MESSAGE),
      };
      if (stack) {
        item.stack = stack;
      }
      enqueue(item);
    } catch (_) {}
  });

  window.addEventListener("unhandledrejection", function (ev) {
    try {
      var reason = ev && ev.reason;
      var msg = "Unhandled promise rejection";
      var stack = "";
      if (reason instanceof Error) {
        msg = reason.message || reason.name || msg;
        if (typeof reason.stack === "string") {
          stack = stripText(reason.stack, MAX_STACK);
        }
      } else if (typeof reason === "string") {
        msg = reason;
      }
      var item = {
        kind: "unhandled_rejection",
        message: stripText(String(msg), MAX_MESSAGE),
      };
      if (stack) {
        item.stack = stack;
      }
      enqueue(item);
    } catch (_) {}
  });

  if (typeof console !== "undefined" && typeof console.error === "function") {
    var origConsoleError = console.error;
    var inConsole = false;
    console.error = function () {
      var args = arguments;
      if (!inConsole) {
        inConsole = true;
        try {
          var parts = [];
          var stack = "";
          for (var i = 0; i < args.length; i++) {
            var a = args[i];
            if (a instanceof Error) {
              parts.push(a.message || a.name || "Error");
              if (!stack && typeof a.stack === "string") {
                stack = stripText(a.stack, MAX_STACK);
              }
            } else if (
              typeof a === "string" ||
              typeof a === "number" ||
              typeof a === "boolean"
            ) {
              parts.push(String(a));
            }
          }
          var msg = parts.length > 0 ? parts.join(" ") : "console.error";
          var item = {
            kind: "console_error",
            message: stripText(msg, MAX_MESSAGE),
          };
          if (stack) {
            item.stack = stack;
          }
          enqueue(item);
        } catch (_) {
        } finally {
          inConsole = false;
        }
      }
      return origConsoleError.apply(console, args);
    };
  }

  // ------------------------------------------------------------------ Core Web Vitals
  var lcpValue = null;
  var inpValue = null;
  var clsValue = 0;
  var clsSeen = false;
  var vitalsFlushed = false;

  function emitVital(name, value) {
    if (typeof value !== "number" || !isFinite(value) || value < 0) {
      return;
    }
    enqueue({
      kind: "web_vital",
      web_vital: { name: name, value: value },
    });
  }

  function flushVitals() {
    if (vitalsFlushed) {
      return;
    }
    vitalsFlushed = true;
    if (lcpValue !== null) emitVital("LCP", lcpValue);
    if (inpValue !== null) emitVital("INP", inpValue);
    if (clsSeen) emitVital("CLS", clsValue);
  }

  if (typeof PerformanceObserver !== "undefined") {
    try {
      var lcpObs = new PerformanceObserver(function (list) {
        var entries = list.getEntries();
        if (entries.length > 0) {
          lcpValue = entries[entries.length - 1].startTime;
        }
      });
      lcpObs.observe({ type: "largest-contentful-paint", buffered: true });
    } catch (_) {}

    try {
      var inpObs = new PerformanceObserver(function (list) {
        var entries = list.getEntries();
        for (var i = 0; i < entries.length; i++) {
          var d = entries[i].duration;
          if (typeof d === "number" && (inpValue === null || d > inpValue)) {
            inpValue = d;
          }
        }
      });
      inpObs.observe({ type: "event", buffered: true, durationThreshold: 40 });
    } catch (_) {}

    try {
      var clsObs = new PerformanceObserver(function (list) {
        var entries = list.getEntries();
        for (var i = 0; i < entries.length; i++) {
          var e = entries[i];
          if (!e.hadRecentInput && typeof e.value === "number") {
            clsValue += e.value;
            clsSeen = true;
          }
        }
      });
      clsObs.observe({ type: "layout-shift", buffered: true });
    } catch (_) {}

    try {
      var paintObs = new PerformanceObserver(function (list) {
        var entries = list.getEntries();
        for (var i = 0; i < entries.length; i++) {
          if (entries[i].name === "first-contentful-paint") {
            emitVital("FCP", entries[i].startTime);
            paintObs.disconnect();
            break;
          }
        }
      });
      paintObs.observe({ type: "paint", buffered: true });
    } catch (_) {}

    try {
      var navObs = new PerformanceObserver(function (list) {
        var entries = list.getEntries();
        if (entries.length > 0) {
          var nav = entries[0];
          if (typeof nav.responseStart === "number" && nav.responseStart >= 0) {
            var start = typeof nav.requestStart === "number" && nav.requestStart > 0 ? nav.requestStart : 0;
            emitVital("TTFB", Math.max(0, nav.responseStart - start));
          }
          navObs.disconnect();
        }
      });
      navObs.observe({ type: "navigation", buffered: true });
    } catch (_) {}
  }

  // ------------------------------------------------------------------ full mode only
  if (mode === "full") {
    var FORM_TAGS = { INPUT: true, TEXTAREA: true, SELECT: true, OPTION: true };

    if (typeof document !== "undefined") {
      document.addEventListener(
        "click",
        function (ev) {
          try {
            var target = ev && ev.target;
            if (!target || typeof target.tagName !== "string") {
              return;
            }
            if (FORM_TAGS[target.tagName] || target.isContentEditable) {
              return;
            }
            var el =
              typeof target.closest === "function"
                ? target.closest('button, a, [role="button"], [role="link"]')
                : null;
            if (!el || FORM_TAGS[el.tagName] || el.isContentEditable) {
              return;
            }
            var tag = el.tagName === "BUTTON" ? "button" : el.tagName === "A" ? "a" : "other";
            var label = el.getAttribute("aria-label") || "";
            if (!label && el.textContent) {
              label = el.textContent.trim().replace(/\s+/g, " ");
            }
            label = stripText(truncate(label, 80), 80);
            // The label is a field, never part of the text: it is personal until a person
            // confirms its class (review T-5, PV-3).
            var item = { kind: "breadcrumb", template: "click " + tag };
            if (label) {
              item.template += " {label}";
              item.fields = { label: label };
            }
            enqueue(item);
          } catch (_) {}
        },
        { capture: true, passive: true }
      );
    }

    var recordNav = function () {
      enqueue({
        kind: "breadcrumb",
        template: "navigate {route}",
        fields: { route: currentRoute() },
      });
    };
    window.addEventListener("popstate", recordNav);
    if (typeof history !== "undefined") {
      var wrapHistory = function (fnName) {
        var orig = history[fnName];
        if (typeof orig !== "function") {
          return;
        }
        history[fnName] = function () {
          var res = orig.apply(history, arguments);
          try {
            recordNav();
          } catch (_) {}
          return res;
        };
      };
      wrapHistory("pushState");
      wrapHistory("replaceState");
    }

    // Failed requests (fetch & XHR) without request/response bodies, headers or query strings.
    // The address is a field: the core stores its unclassified parts as pseudonyms.
    var METHODS = /^(GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS)$/;
    var failedRequest = function (method, url, outcome, status, started) {
      enqueue({
        kind: "failed_request",
        template: (METHODS.test(method) ? method : "OTHER") + " {url} -> " + outcome,
        fields: {
          url: stripText(url, MAX_ROUTE) || "/",
          method: method,
          status: status,
          duration_ms: Math.max(0, Date.now() - started),
        },
      });
    };
    if (origFetch) {
      window.fetch = function (input, init) {
        var rawUrl = "";
        var method = "GET";
        try {
          if (typeof input === "string") {
            rawUrl = input;
          } else if (input && typeof input.url === "string") {
            rawUrl = input.url;
            if (typeof input.method === "string") method = input.method;
          } else if (input && typeof input.toString === "function") {
            rawUrl = input.toString();
          }
          if (init && typeof init.method === "string") {
            method = init.method;
          }
        } catch (_) {}
        method = truncate(String(method).toUpperCase(), 16);
        if (isReservedPath(rawUrl)) {
          return origFetch(input, init);
        }
        var cleanUrl = stripUrl(rawUrl);
        var started = Date.now();
        return origFetch(input, init).then(
          function (res) {
            if (res && !res.ok) {
              failedRequest(method, cleanUrl, res.status, res.status, started);
            }
            return res;
          },
          function (err) {
            failedRequest(method, cleanUrl, "network_error", 0, started);
            throw err;
          }
        );
      };
    }

    if (typeof XMLHttpRequest !== "undefined" && XMLHttpRequest.prototype) {
      var xhrMeta = new WeakMap();
      var origOpen = XMLHttpRequest.prototype.open;
      var origSend = XMLHttpRequest.prototype.send;
      XMLHttpRequest.prototype.open = function (method, url) {
        try {
          var urlStr = typeof url === "string" ? url : String(url || "");
          if (!isReservedPath(urlStr)) {
            xhrMeta.set(this, {
              method: truncate(String(method || "GET").toUpperCase(), 16),
              url: stripUrl(urlStr),
              started: 0,
            });
          } else {
            xhrMeta.delete(this);
          }
        } catch (_) {}
        return origOpen.apply(this, arguments);
      };
      XMLHttpRequest.prototype.send = function () {
        var meta = xhrMeta.get(this);
        if (meta) {
          meta.started = Date.now();
          this.addEventListener(
            "loadend",
            function () {
              try {
                var st = typeof this.status === "number" ? this.status : 0;
                if (st === 0 || st >= 400) {
                  failedRequest(meta.method, meta.url, st, st, meta.started);
                }
              } catch (_) {}
            },
            { once: true }
          );
        }
        return origSend.apply(this, arguments);
      };
    }
  }

  // ------------------------------------------------------------------ lifecycle flush
  if (typeof document !== "undefined") {
    document.addEventListener("visibilitychange", function () {
      if (document.visibilityState === "hidden") {
        flushVitals();
        flush();
      }
    });
  }
  window.addEventListener("pagehide", function () {
    flushVitals();
    flush();
  });

  // ------------------------------------------------------------------ report widget button
  function mountWidget() {
    if (!widgetEnabled || !/^https?:\/\//.test(reportUrl)) {
      return;
    }
    if (typeof document === "undefined" || !document.documentElement) {
      return;
    }
    if (document.querySelector('[data-ruum-report-widget="1"]')) {
      return;
    }
    var host = document.createElement("div");
    host.setAttribute("data-ruum-report-widget", "1");
    var posCss = "bottom:16px;right:16px;";
    if (widgetPosition === "bottom_left") posCss = "bottom:16px;left:16px;";
    else if (widgetPosition === "top_right") posCss = "top:16px;right:16px;";
    else if (widgetPosition === "top_left") posCss = "top:16px;left:16px;";

    var root = typeof host.attachShadow === "function" ? host.attachShadow({ mode: "open" }) : host;
    var style = document.createElement("style");
    style.textContent =
      "button{position:fixed;" +
      posCss +
      "z-index:2147483647;font:500 13px/1.2 system-ui,-apple-system,sans-serif;" +
      "padding:8px 12px;border-radius:999px;border:1px solid rgba(0,0,0,.15);" +
      "background:#18181b;color:#fff;cursor:pointer;box-shadow:0 2px 8px rgba(0,0,0,.18)}" +
      "button:hover{background:#27272a}";
    var btn = document.createElement("button");
    btn.type = "button";
    btn.setAttribute("aria-label", "Report a problem");
    btn.textContent = "Report a problem";
    btn.addEventListener("click", function () {
      var target =
        reportUrl.replace(/\/+$/, "") +
        "?app_origin=" +
        encodeURIComponent(window.location.origin);
      window.open(target, "_blank", "noopener");
    });
    root.appendChild(style);
    root.appendChild(btn);
    (document.body || document.documentElement).appendChild(host);
  }

  if (widgetEnabled) {
    if (typeof document !== "undefined" && document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", mountWidget, { once: true });
    } else {
      mountWidget();
    }
  }
})(typeof __RUUM_CFG__ !== "undefined" ? __RUUM_CFG__ : {});
