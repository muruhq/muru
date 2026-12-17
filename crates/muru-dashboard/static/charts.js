// The dashboard's charts (design specification section 10.7): requests
// and errors per second, the median and 95th percentile of total time,
// requests in flight with WebSockets open, where the requests' time
// went phase by phase, what they waited for beside how busy the workers
// were and, for a node, how the edge itself kept up, over the last hour
// at one second or the last day at one minute, from /v1/history, kept
// live by the /v1/history/stream events.

(function () {
  "use strict";

  var ranges = { "1h": 3600, "24h": 1440 };
  var range = new URLSearchParams(window.location.search).get("range") === "24h" ? "24h" : "1h";

  // The phases in the order a request goes through them, which is the
  // order a point carries them in from its tenth value, each with the
  // group its colour comes from: Muru's own, queued for a worker,
  // delayed inside it, the application.

  var phases = [
    { key: "edge", label: "edge", group: "muru" },
    { key: "queue", label: "queue", group: "queued" },
    { key: "transit", label: "transit", group: "muru" },
    { key: "pickup", label: "pickup", group: "delayed" },
    { key: "gil", label: "gil", group: "delayed" },
    { key: "prepare", label: "prepare", group: "muru" },
    { key: "loop", label: "loop", group: "delayed" },
    { key: "handler", label: "handler", group: "app" },
    { key: "return", label: "return", group: "muru" },
    { key: "body", label: "body", group: "app" },
  ];

  // Where each series is in a point.

  var places = {
    ts: 0, rps: 1, errors: 2, p50: 3, p95: 4, inflight: 5, websockets: 7, total: 8,
    gilwait: 19, loopheld: 20, gcpause: 21, utilisation: 22, edgelag: 23, edgecpu: 24,
  };

  phases.forEach(function (phase, index) { places[phase.key] = 9 + index; });

  // Shares are drawn as percentages.

  var percentages = { utilisation: true, edgecpu: true };
  var series = {};
  var charts = [];

  Object.keys(places).forEach(function (key) { series[key] = []; });

  function push(point) {
    Object.keys(places).forEach(function (key) {
      var value = point[places[key]] || 0;
      series[key].push(percentages[key] ? value * 100 : value);
    });

    while (series.ts.length > ranges[range]) {
      Object.keys(series).forEach(function (key) { series[key].shift(); });
    }
  }

  function data(keys) {
    return [series.ts].concat(keys.map(function (key) { return series[key]; }));
  }

  // A stacked chart draws each series as the sum of itself and those
  // below it, from the top of the stack down, so that each one's fill
  // covers the part of the one above that is not its own.

  function stacked(keys) {
    var sums = [];
    var running = series.ts.map(function () { return 0; });

    keys.forEach(function (key) {
      running = running.map(function (sum, index) { return sum + (series[key][index] || 0); });
      sums.push(running);
    });

    return [series.ts].concat(sums.reverse());
  }

  function colours() {
    var dark = window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches;
    return {
      axis: dark ? "#9fb3c8" : "#627d98",
      grid: dark ? "#243b53" : "#e4ebf2",
      one: "#2f6fed",
      two: "#b42318",
      three: "#946200",
      four: dark ? "#9fb3c8" : "#627d98",
      muru: dark ? ["#3b82f6", "#60a5fa", "#93c5fd", "#bfdbfe"] : ["#1d4ed8", "#2f6fed", "#60a5fa", "#93c5fd"],
      queued: dark ? ["#a78bfa"] : ["#7c3aed"],
      delayed: dark ? ["#fbbf24", "#f97316", "#ef4444"] : ["#d97706", "#ea580c", "#b42318"],
      app: dark ? ["#34d399", "#6ee7b7"] : ["#0f6b3a", "#34a06a"],
    };
  }

  function rounded(value, unit) {
    if (value == null) {
      return "-";
    }

    var places = Math.abs(value) < 1 && value !== 0 ? 1000 : 10;
    return (Math.round(value * places) / places) + unit;
  }

  function axis(c, unit, scale, side) {
    var options = {
      stroke: c.axis,
      grid: { stroke: c.grid, show: side !== 1 },
      size: 60,
      values: function (u, values) {
        return values.map(function (v) { return v + unit; });
      },
    };

    if (scale) {
      options.scale = scale;
    }

    if (side) {
      options.side = side;
    }

    return options;
  }

  // A chart of lines: `keys` against the left axis in `unit`, and
  // `right`, when given, against an axis of its own on the right.

  function chart(element, title, keys, labels, unit, right) {
    if (!element) {
      return;
    }

    var c = colours();
    var all = keys.concat(right ? right.keys : []);
    var options = {
      title: title,
      width: element.clientWidth || 600,
      height: 180,
      cursor: { drag: { x: false, y: false } },
      legend: { show: true },
      scales: { x: { time: true } },
      axes: [{ stroke: c.axis, grid: { stroke: c.grid } }, axis(c, unit)],
      series: [{}].concat(keys.map(function (key, index) {
        return {
          label: labels[index],
          stroke: [c.one, c.two, c.three][index],
          width: 1.5,
          points: { show: false },
          value: function (u, v) { return rounded(v, unit); },
        };
      })),
    };

    if (right) {
      options.scales[right.scale] = { range: right.range };
      options.axes.push(axis(c, right.unit, right.scale, 1));
      right.keys.forEach(function (key, index) {
        options.series.push({
          label: right.labels[index],
          scale: right.scale,
          stroke: c.four,
          width: 1,
          dash: [4, 3],
          points: { show: false },
          value: function (u, v) { return rounded(v, right.unit); },
        });
      });
    }

    var plot = new uPlot(options, data(all), element);
    charts.push({ plot: plot, element: element, data: function () { return data(all); } });
  }

  // Where the time went: the mean time per request in each phase,
  // stacked in the order a request goes through them, in milliseconds.
  // The legend gives each phase's own time and its share of the total
  // at the point under the cursor, or at the last point.

  function phaseChart(element, title) {
    if (!element) {
      return;
    }

    var c = colours();
    var used = { muru: 0, queued: 0, delayed: 0, app: 0 };
    var coloured = phases.map(function (phase) {
      var shades = c[phase.group];
      var colour = shades[used[phase.group] % shades.length];
      used[phase.group] += 1;
      return colour;
    });
    var keys = phases.map(function (phase) { return phase.key; });

    function own(key, index) {
      var at = index == null ? series.ts.length - 1 : index;
      var value = series[key][at] || 0;
      var total = keys.reduce(function (sum, other) { return sum + (series[other][at] || 0); }, 0);
      var share = total > 0 ? Math.round(value / total * 100) : 0;
      return rounded(value, " ms") + " (" + share + "%)";
    }

    // The series from the top of the stack down.

    var order = phases.map(function (phase, index) { return index; }).reverse();
    var options = {
      title: title,
      width: element.clientWidth || 600,
      height: 180,
      cursor: { drag: { x: false, y: false } },
      legend: { show: true },
      scales: { x: { time: true } },
      axes: [{ stroke: c.axis, grid: { stroke: c.grid } }, axis(c, " ms")],
      series: [{}].concat(order.map(function (index) {
        return {
          label: phases[index].label,
          stroke: coloured[index],
          fill: coloured[index],
          width: 1,
          points: { show: false },
          value: function (u, v, seriesIndex, at) { return own(phases[index].key, at); },
        };
      })),
    };
    var plot = new uPlot(options, stacked(keys), element);
    charts.push({ plot: plot, element: element, data: function () { return stacked(keys); } });
  }

  function redraw() {
    charts.forEach(function (entry) {
      entry.plot.setData(entry.data());
    });
  }

  function resize() {
    charts.forEach(function (entry) {
      entry.plot.setSize({ width: entry.element.clientWidth || 600, height: 180 });
    });
  }

  function start() {
    var section = document.getElementById("charts");

    if (!section || typeof uPlot === "undefined") {
      return;
    }

    section.querySelectorAll("a[data-range]").forEach(function (link) {
      if (link.getAttribute("data-range") === range) {
        link.classList.add("current");
      }
    });

    fetch("v1/history?range=" + range, { cache: "no-store" })
      .then(function (response) { return response.json(); })
      .then(function (body) {
        body.points.forEach(push);
        chart(document.getElementById("chart-rate"), "Requests and errors per second", ["rps", "errors"], ["requests/s", "errors/s"], "");
        chart(document.getElementById("chart-latency"), "Total time", ["p50", "p95"], ["p50", "p95"], " ms");
        chart(document.getElementById("chart-open"), "In flight and WebSockets open", ["inflight", "websockets"], ["requests in flight", "WebSockets open"], "");
        phaseChart(document.getElementById("chart-phases"), "Where the time went: mean per request, by phase");
        chart(
          document.getElementById("chart-waits"), "What requests waited for, p95",
          ["gilwait", "loopheld", "gcpause"], ["GIL", "event loop", "garbage collection"], " ms",
          { keys: ["utilisation"], labels: ["capacity in use"], unit: "%", scale: "share", range: [0, 100] }
        );
        chart(
          document.getElementById("chart-edge"), "The edge: loop lag p95 and CPU",
          ["edgelag"], ["loop lag p95"], " ms",
          { keys: ["edgecpu"], labels: ["CPU, of one core"], unit: "%", scale: "share", range: [0, 100] }
        );
        window.addEventListener("resize", resize);

        if (range === "1h" && typeof EventSource !== "undefined") {
          var stream = new EventSource("v1/history/stream");
          stream.addEventListener("point", function (event) {
            push(JSON.parse(event.data));
            redraw();
          });
        }
      })
      .catch(function (error) {
        section.insertAdjacentText("beforeend", "the history could not be loaded: " + error);
      });
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", start);
  } else {
    start();
  }
})();
