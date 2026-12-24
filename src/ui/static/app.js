(function () {
  "use strict";

  var tokenMeta = document.querySelector('meta[name="veritas-token"]');
  var SESSION_TOKEN = tokenMeta ? tokenMeta.getAttribute("content") || "" : "";
  var currentRunId = null;

  var apiClient = {
    get: function (path) {
      return fetch(path, {
        method: "GET",
        headers: { Accept: "application/json" }
      }).then(handleJson);
    },
    post: function (path, body) {
      return fetch(path, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Veritas-Token": SESSION_TOKEN
        },
        body: JSON.stringify(body || {})
      }).then(handleJson);
    }
  };

  function handleJson(res) {
    return res.json().catch(function () {
      return { error: "Invalid JSON response" };
    }).then(function (data) {
      if (!res.ok) {
        var err = new Error(data.error || ("HTTP " + res.status));
        err.status = res.status;
        err.data = data;
        throw err;
      }
      return data;
    });
  }

  function clearEl(el) {
    while (el.firstChild) {
      el.removeChild(el.firstChild);
    }
  }

  function el(tag, className, text) {
    var node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function showBanner(msg, kind) {
    var b = document.getElementById("global-banner");
    b.textContent = msg;
    b.className = "banner " + (kind || "ok");
  }

  function hideBanner() {
    var b = document.getElementById("global-banner");
    b.className = "banner hidden";
  }

  function statusPillClass(status) {
    if (status === "succeeded" || status === "approved" || status === "completed") return "pill pill-ok";
    if (status === "waiting_approval" || status === "pending") return "pill pill-warn";
    if (status === "failed" || status === "rejected" || status === "expired") return "pill pill-err";
    return "pill";
  }

  function switchView(name) {
    var titles = {
      overview: "Executive Overview",
      approvals: "3-Tier CFF Approval Inbox",
      runs: "Runs & Live DAG Inspector",
      prompt: "1-Turn Prompt Coach & WorkOrders",
      org: "Org Bootstrap & Governance"
    };
    document.getElementById("view-title").textContent = titles[name] || "Veritas";
    document.querySelectorAll(".nav-item").forEach(function (btn) {
      btn.classList.toggle("active", btn.getAttribute("data-view") === name);
    });
    document.querySelectorAll(".view").forEach(function (sec) {
      sec.classList.toggle("active", sec.id === "view-" + name);
    });
  }

  function renderOverview(data) {
    document.getElementById("state-dir-label").textContent = data.state_dir || ".veritas";

    var kpiBox = document.getElementById("overview-kpis");
    clearEl(kpiBox);
    var kpis = [
      ["Total Runs", String(data.total_runs || 0)],
      ["Succeeded", String(data.succeeded_runs || 0)],
      ["Pending Approvals", String((data.pending_approvals || []).length)],
      ["Monthly Burn (USD)", "$" + Number(data.monthly_spend_usd || 0).toFixed(4)]
    ];
    kpis.forEach(function (pair) {
      var card = el("div", "kpi-card");
      card.appendChild(el("div", "kpi-label", pair[0]));
      card.appendChild(el("div", "kpi-value", pair[1]));
      kpiBox.appendChild(card);
    });

    var pending = data.pending_approvals || [];
    var badge = document.getElementById("nav-approval-badge");
    badge.textContent = String(pending.length);
    badge.classList.toggle("hidden", pending.length === 0);
    document.getElementById("overview-approvals-count").textContent = pending.length + " waiting";

    var appList = document.getElementById("overview-approvals-list");
    clearEl(appList);
    if (pending.length === 0) {
      appList.appendChild(el("div", "muted", "No pending approval gates."));
    } else {
      pending.slice(0, 5).forEach(function (a) {
        var card = el("div", "row-card clickable");
        var top = el("div", "row-top");
        top.appendChild(el("span", "row-title", a.workflow_name + " / " + a.gate_id));
        top.appendChild(el("span", "pill pill-warn", "quorum " + a.approvals_received + "/" + a.required_quorum));
        card.appendChild(top);
        card.appendChild(el("div", "muted", a.summary));
        card.addEventListener("click", function () { switchView("approvals"); });
        appList.appendChild(card);
      });
    }

    var runs = data.recent_runs || [];
    document.getElementById("overview-runs-count").textContent = runs.length + " recent";
    var runList = document.getElementById("overview-runs-list");
    clearEl(runList);
    if (runs.length === 0) {
      runList.appendChild(el("div", "muted", "No runs recorded yet."));
    } else {
      runs.forEach(function (r) {
        var card = el("div", "row-card clickable");
        var top = el("div", "row-top");
        top.appendChild(el("span", "row-title", r.workflow_name));
        top.appendChild(el("span", statusPillClass(r.status), r.status));
        card.appendChild(top);
        card.appendChild(el("div", "mono muted", r.run_id));
        card.addEventListener("click", function () {
          switchView("runs");
          loadRunBriefing(r.run_id);
        });
        runList.appendChild(card);
      });
    }
  }

  function renderApprovals(items) {
    var box = document.getElementById("approvals-inbox");
    clearEl(box);
    if (!items || items.length === 0) {
      box.appendChild(el("div", "muted", "All approval gates are clear."));
      return;
    }
    items.forEach(function (item) {
      var card = el("div", "row-card");
      var top = el("div", "row-top");
      top.appendChild(el("span", "row-title", item.workflow_name + " · " + item.gate_id));
      top.appendChild(el("span", "pill pill-warn", "hash:" + item.packet_hash_short));
      card.appendChild(top);

      card.appendChild(el("div", "muted", "Run: " + item.run_id + " · Approvers: " + (item.approver_groups || []).join(", ")));
      card.appendChild(el("div", "", item.summary));

      var actorInput = el("input", "input");
      actorInput.type = "text";
      actorInput.placeholder = "Approver identity (e.g. lead@veritas.local)";

      var commentInput = el("input", "input");
      commentInput.type = "text";
      commentInput.placeholder = item.requires_packet_hash
        ? "Mandatory review comment (required for Tier 2 / High-Risk)"
        : "Optional review comment";

      var actions = el("div", "row-actions");
      var btnApprove = el("button", "btn-primary", item.requires_packet_hash ? "Approve (TOCTOU Verified)" : "Approve");
      btnApprove.type = "button";
      btnApprove.addEventListener("click", function () {
        hideBanner();
        apiClient.post(
          "/api/v1/approvals/" + encodeURIComponent(item.run_id) + "/" + encodeURIComponent(item.gate_id) + "/decide",
          {
            actor: actorInput.value.trim(),
            decision: "approved",
            comment: commentInput.value.trim(),
            packet_hash: item.packet_hash_short
          }
        ).then(function () {
          showBanner("Approved gate '" + item.gate_id + "' on " + item.run_id, "ok");
          refreshAll();
        }).catch(function (err) {
          showBanner("Approval blocked (" + (err.status || "ERR") + "): " + err.message, "err");
        });
      });

      var btnReject = el("button", "btn-danger", "Reject");
      btnReject.type = "button";
      btnReject.addEventListener("click", function () {
        hideBanner();
        apiClient.post(
          "/api/v1/approvals/" + encodeURIComponent(item.run_id) + "/" + encodeURIComponent(item.gate_id) + "/decide",
          {
            actor: actorInput.value.trim() || "reviewer@veritas.local",
            decision: "rejected",
            comment: commentInput.value.trim() || "Rejected via UI",
            packet_hash: item.packet_hash_short
          }
        ).then(function () {
          showBanner("Rejected gate '" + item.gate_id + "'", "ok");
          refreshAll();
        }).catch(function (err) {
          showBanner("Reject failed: " + err.message, "err");
        });
      });

      actions.appendChild(btnApprove);
      actions.appendChild(btnReject);

      card.appendChild(actorInput);
      card.appendChild(commentInput);
      card.appendChild(actions);
      box.appendChild(card);
    });
  }

  function renderRunsList(runs) {
    var box = document.getElementById("runs-list");
    clearEl(box);
    if (!runs || runs.length === 0) {
      box.appendChild(el("div", "muted", "No runs recorded."));
      return;
    }
    runs.forEach(function (r) {
      var card = el("div", "row-card clickable");
      var top = el("div", "row-top");
      top.appendChild(el("span", "row-title", r.workflow_name));
      top.appendChild(el("span", statusPillClass(r.status), r.status));
      card.appendChild(top);
      card.appendChild(el("div", "mono muted", r.run_id));
      card.addEventListener("click", function () { loadRunBriefing(r.run_id); });
      box.appendChild(card);
    });
  }

  function renderSvgDag(tasks) {
    var container = document.getElementById("run-dag-canvas");
    clearEl(container);
    if (!tasks || tasks.length === 0) {
      container.appendChild(el("div", "muted", "No tasks in run."));
      return;
    }
    var ns = "http://www.w3.org/2000/svg";
    var nodeW = 165;
    var nodeH = 54;
    var gap = 28;
    var totalW = Math.max(420, tasks.length * (nodeW + gap) + 20);
    var svg = document.createElementNS(ns, "svg");
    svg.setAttribute("width", String(totalW));
    svg.setAttribute("height", "90");
    svg.setAttribute("viewBox", "0 0 " + totalW + " 90");

    tasks.forEach(function (t, idx) {
      var x = 14 + idx * (nodeW + gap);
      var y = 18;
      if (idx > 0) {
        var line = document.createElementNS(ns, "line");
        line.setAttribute("x1", String(x - gap));
        line.setAttribute("y1", String(y + nodeH / 2));
        line.setAttribute("x2", String(x));
        line.setAttribute("y2", String(y + nodeH / 2));
        line.setAttribute("stroke", "#4b5563");
        line.setAttribute("stroke-width", "1.5");
        svg.appendChild(line);
      }

      var rect = document.createElementNS(ns, "rect");
      rect.setAttribute("x", String(x));
      rect.setAttribute("y", String(y));
      rect.setAttribute("width", String(nodeW));
      rect.setAttribute("height", String(nodeH));
      rect.setAttribute("rx", "8");
      rect.setAttribute("fill", "#161920");
      var stroke = "#5e6ad2";
      if (t.status === "succeeded") stroke = "#34d399";
      else if (t.status === "waiting_approval") stroke = "#fbbf24";
      else if (t.status === "failed") stroke = "#f87171";
      rect.setAttribute("stroke", stroke);
      rect.setAttribute("stroke-width", "1.5");
      svg.appendChild(rect);

      var title = document.createElementNS(ns, "text");
      title.setAttribute("x", String(x + 10));
      title.setAttribute("y", String(y + 22));
      title.setAttribute("fill", "#f3f5f9");
      title.setAttribute("font-size", "12");
      title.setAttribute("font-weight", "600");
      title.textContent = t.task_id.slice(0, 18);
      svg.appendChild(title);

      var sub = document.createElementNS(ns, "text");
      sub.setAttribute("x", String(x + 10));
      sub.setAttribute("y", String(y + 40));
      sub.setAttribute("fill", "#a1a9b8");
      sub.setAttribute("font-size", "11");
      var dur = t.duration_ms !== null && t.duration_ms !== undefined ? (" · " + t.duration_ms + "ms") : "";
      sub.textContent = t.status + dur;
      svg.appendChild(sub);
    });

    container.appendChild(svg);
  }

  function loadRunBriefing(runId) {
    currentRunId = runId;
    apiClient.get("/api/v1/runs/" + encodeURIComponent(runId) + "/briefing").then(function (b) {
      document.getElementById("run-detail-title").textContent = b.workflow_name + " (" + b.run_id + ")";
      var resumeBtn = document.getElementById("btn-resume-run");
      resumeBtn.classList.toggle("hidden", b.status === "succeeded");

      renderSvgDag(b.tasks || []);

      var body = document.getElementById("run-detail-body");
      clearEl(body);
      body.appendChild(el(
        "div",
        "row-card",
        "Status: " + b.status + " · Progress: " + b.progress_pct + "% (" + b.tasks_succeeded + "/" + b.tasks_total + ") · Run Cost: $" + Number(b.run_cost_usd || 0).toFixed(4)
      ));
      if (b.bottleneck_task_id) {
        body.appendChild(el("div", "muted", "Critical Path Bottleneck: " + b.bottleneck_task_id + " (" + b.bottleneck_duration_ms + "ms)"));
      }
      body.appendChild(el("div", "muted", "Next Action: " + b.next_action));

      if (b.artifacts && b.artifacts.length > 0) {
        b.artifacts.forEach(function (a) {
          body.appendChild(el("div", "row-card mono", "Artifact: " + a.name + " (" + a.size_bytes + "B) sha256=" + String(a.sha256 || "").slice(0, 12)));
        });
      }
    }).catch(function (err) {
      showBanner("Failed to load run briefing: " + err.message, "err");
    });
  }

  function renderWorkOrders(items) {
    document.getElementById("wo-count").textContent = (items || []).length + " tickets";
    var box = document.getElementById("work-orders-list");
    clearEl(box);
    if (!items || items.length === 0) {
      box.appendChild(el("div", "muted", "No WorkOrders recorded."));
      return;
    }
    items.forEach(function (wo) {
      var card = el("div", "row-card");
      var top = el("div", "row-top");
      top.appendChild(el("span", "row-title", wo.ticket_id + " · " + wo.title));
      top.appendChild(el("span", statusPillClass(wo.status), wo.status));
      card.appendChild(top);
      card.appendChild(el("div", "mono muted", "SOP: " + wo.sop_path + (wo.run_id ? " · Run: " + wo.run_id : "")));
      box.appendChild(card);
    });
  }

  function renderGovernance(data) {
    var box = document.getElementById("governance-summary");
    clearEl(box);
    var depts = data.departments || {};
    var deptKeys = Object.keys(depts);
    if (deptKeys.length === 0) {
      box.appendChild(el("div", "muted", "No monthly FinOps ledger entries yet."));
    } else {
      deptKeys.forEach(function (k) {
        var d = depts[k];
        box.appendChild(el("div", "row-card mono", k + " · monthly=$" + Number(d.monthly_spent_usd || 0).toFixed(4) + " · daily=$" + Number(d.daily_spent_usd || 0).toFixed(4)));
      });
    }
    var cards = data.scorecards || [];
    cards.forEach(function (c) {
      box.appendChild(el("div", "row-card mono", "Role " + c.role_id + " · tasks=" + c.total_tasks + " · completion=" + Math.round(c.completion_rate * 100) + "% · avg_score=" + Number(c.avg_score || 0).toFixed(1)));
    });
  }

  function refreshAll() {
    apiClient.get("/api/v1/overview").then(function (ov) {
      document.getElementById("health-pill").textContent = "Connected";
      document.getElementById("health-pill").className = "pill pill-ok";
      renderOverview(ov);
      renderApprovals(ov.pending_approvals || []);
      renderRunsList(ov.recent_runs || []);
      renderWorkOrders(ov.work_orders || []);
      renderGovernance(ov.governance || {});
    }).catch(function (err) {
      document.getElementById("health-pill").textContent = "Disconnected";
      document.getElementById("health-pill").className = "pill pill-err";
      showBanner("API Error: " + err.message, "err");
    });
  }

  // Event wiring
  document.querySelectorAll(".nav-item").forEach(function (btn) {
    btn.addEventListener("click", function () {
      switchView(btn.getAttribute("data-view"));
    });
  });

  document.getElementById("btn-theme").addEventListener("click", function () {
    var html = document.documentElement;
    var next = html.getAttribute("data-theme") === "dark" ? "light" : "dark";
    html.setAttribute("data-theme", next);
    document.getElementById("btn-theme").textContent = next === "dark" ? "Light Mode" : "Dark Mode";
  });

  document.getElementById("btn-refresh").addEventListener("click", function () {
    hideBanner();
    refreshAll();
  });

  document.getElementById("btn-resume-run").addEventListener("click", function () {
    if (!currentRunId) return;
    hideBanner();
    apiClient.post("/api/v1/runs/" + encodeURIComponent(currentRunId) + "/resume", {}).then(function (st) {
      showBanner("Resumed run '" + st.run_id + "' -> " + st.status, "ok");
      loadRunBriefing(st.run_id);
      refreshAll();
    }).catch(function (err) {
      showBanner("Resume failed: " + err.message, "err");
    });
  });

  document.getElementById("btn-analyze-prompt").addEventListener("click", function () {
    var raw = document.getElementById("prompt-input").value;
    hideBanner();
    apiClient.post("/api/v1/prompt/analyze", { prompt: raw }).then(function (a) {
      var pill = document.getElementById("prompt-score-pill");
      pill.textContent = a.score + "/100 (" + a.grade + ")";
      pill.className = a.ready_to_execute ? "pill pill-ok" : "pill pill-warn";

      var rub = document.getElementById("prompt-rubric");
      clearEl(rub);
      (a.dimensions || []).forEach(function (d) {
        var row = el("div", "row-card");
        var top = el("div", "row-top");
        top.appendChild(el("span", "row-title", d.dimension));
        top.appendChild(el("span", d.present ? "pill pill-ok" : "pill pill-warn", d.score + "/" + d.max_score));
        row.appendChild(top);
        if (!d.present) row.appendChild(el("div", "muted", d.suggestion));
        rub.appendChild(row);
      });
      if (a.injection_warnings && a.injection_warnings.length > 0) {
        rub.appendChild(el("div", "row-card pill-err", "OWASP LLM01 Warning: " + a.injection_warnings.join(", ")));
      }

      var qBox = document.getElementById("prompt-questions");
      clearEl(qBox);
      (a.clarifying_questions || []).forEach(function (q) {
        var qc = el("div", "row-card");
        qc.appendChild(el("div", "row-title", "[" + q.id + "] " + q.question));
        qc.appendChild(el("div", "muted", "Default: " + q.recommended_default));
        qBox.appendChild(qc);
      });
    }).catch(function (err) {
      showBanner("Analyze failed: " + err.message, "err");
    });
  });

  document.getElementById("btn-compile-prompt").addEventListener("click", function () {
    var raw = document.getElementById("prompt-input").value;
    hideBanner();
    apiClient.post("/api/v1/prompt/compile", { prompt: raw }).then(function (c) {
      var pill = document.getElementById("prompt-score-pill");
      pill.textContent = "explicit " + c.user_explicit_score + " / coverage " + c.contract_coverage_score;
      pill.className = "pill pill-ok";
      var pre = document.getElementById("prompt-compiled-out");
      pre.textContent = c.structured_prompt;
      pre.classList.remove("hidden");
    }).catch(function (err) {
      showBanner("Compile failed: " + err.message, "err");
    });
  });

  document.getElementById("btn-bootstrap").addEventListener("click", function () {
    hideBanner();
    apiClient.post("/api/v1/company/bootstrap", {
      dir: document.getElementById("boot-dir").value.trim(),
      name: document.getElementById("boot-name").value.trim(),
      preset: document.getElementById("boot-preset").value
    }).then(function (res) {
      var pre = document.getElementById("boot-result");
      pre.textContent = JSON.stringify(res, null, 2);
      pre.classList.remove("hidden");
      showBanner("Bootstrapped validated Company OS in " + res.output_dir, "ok");
    }).catch(function (err) {
      showBanner("Bootstrap failed: " + err.message, "err");
    });
  });

  refreshAll();
})();
