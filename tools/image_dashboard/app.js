"use strict";
const $ = (id) => document.getElementById(id);
const theme = $("theme");
function applyTheme(mode) {
  theme.value = mode === "dark" || mode === "light" ? mode : "auto";
  document.documentElement.dataset.theme = theme.value;
}
applyTheme(localStorage.getItem("theme"));
theme.onchange = () => {
  applyTheme(theme.value);
  localStorage.setItem("theme", theme.value);
};
const names = { codex: "Codex", openai: "OpenAI", gemini: "Gemini", moss: "MOSS", deepseek: "DeepSeek" };
const states = {
  succeeded: "已成功",
  generating: "生成中",
  reviewing: "审核中",
  awaiting_confirmation: "待确认",
  expired: "已过期",
  cancelled: "已取消",
  blocked: "已拦截",
  failed: "失败",
  unknown: "结果未知",
  started: "已开始",
};
const stages = {
  pre_review: "前置审核",
  rewrite: "提示词润色",
  post_review: "二次审核",
  generate: "生成图片",
};
const roles = { original: "原图", reference: "参考图", delivery: "发送副本" };
const tabs = { gallery: "图片归档", jobs: "任务记录", account: "账号与配置" };
const fields = ["provider", "state", "days", "q"];
let tab = "gallery",
  page = 1,
  items = [],
  selected = -1,
  version = 0,
  detailVersion = 0,
  timer;
let hidden = localStorage.getItem("hidden") === "1";
const time = (value, short = false) =>
  value
    ? new Date(value).toLocaleString("zh-CN", {
        year: short ? undefined : "numeric",
        month: "2-digit",
        day: "2-digit",
        hour: "2-digit",
        minute: "2-digit",
        hour12: false,
      })
    : "—";
const bytes = (n) => (n >= 1048576 ? (n / 1048576).toFixed(1) + " MiB" : Math.ceil(n / 1024) + " KiB");
const modelName = (name) => names[name] || name || "未记录";
const color = (state) =>
  ({
    succeeded: "good",
    failed: "bad",
    blocked: "bad",
    unknown: "warn",
    generating: "good",
    reviewing: "warn",
    awaiting_confirmation: "warn",
  })[state] || "muted";
function node(tag, cls = "", ...children) {
  const el = document.createElement(tag);
  el.className = cls;
  el.append(...children);
  return el;
}
const div = (cls, ...content) => node("div", cls, ...content);
const span = (cls, text) => node("span", cls, text);
const row = (key, val) => div("row kv", span("key", key), val instanceof Node ? val : span("", val ?? "—"));
function button(cls, action, ...content) {
  const el = node("button", cls, ...content);
  el.onclick = action;
  return el;
}
function status(item) {
  return span(
    "dot " + (item.stale ? "warn" : color(item.state)),
    (states[item.state] || item.state) + (item.stale ? " · 久未更新" : ""),
  );
}
async function get(path) {
  const res = await fetch(path, { cache: "no-store" });
  if (!res.ok) throw new Error("读取失败");
  return res.json();
}
function panel(title, ...children) {
  return div("panel", node("h2", "", title), ...children);
}
function overview({ settings: s, stats: m }) {
  const channel = s.channels[0],
    login = s.login;
  const identity = login ? login.email : modelName(channel.name);
  const valid = login ? login.state === "本地有效" : channel.configured;
  const label = login ? login.state : valid ? "已配置密钥" : "未配置密钥";
  $("identity").hidden = tab === "account";
  $("identity").replaceChildren(
    span("avatar", modelName(channel.name)[0]),
    div(
      "",
      node("strong", "", identity),
      div("muted", span(valid ? "dot good" : "dot warn", label), " · 账号详情 ›"),
    ),
  );
  const title = m
    ? {
        gallery: `${m.originals} 张原图　/　${bytes(m.size)}　/　${m.unusual} 张有图但任务未成功`,
        jobs: `${m.jobs} 个任务　/　${m.succeeded} 个成功　/　${m.rooms} 个会话来源`,
        account: "按绘图插件配置读取 · 不请求模型或刷新登录",
      }[tab]
    : "归档暂不可用";
  $("subtitle").textContent = title;
  if (tab === "account") {
    const loginPanel = panel(
      "绘图账号",
      row("GPT 通道", modelName(channel.name)),
      row("凭据状态", span(valid ? "dot good" : "dot warn", label)),
    );
    if (login)
      loginPanel.append(
        row("选择方式", login.mode),
        row("账号邮箱", identity),
        row("本地到期时间", time(login.expires)),
      );
    loginPanel.append(
      node("p", "muted", "本地凭据状态不代表远端额度或授权结果。历史任务未记录订阅邮箱，不按当前账号倒推。"),
    );
    const channels = panel("模型与通道");
    s.channels.forEach((ch, i) =>
      channels.append(
        row(
          ["GPT 绘图", "Nano Banana", "MOSS 绘图", "审核与润色"][i],
          div(
            "",
            modelName(ch.name) + " · " + ch.model,
            div("muted", ch.configured === null ? "订阅登录" : ch.configured ? "已配置密钥" : "未配置密钥"),
          ),
        ),
      ),
    );
    $("account").replaceChildren(
      loginPanel,
      channels,
      panel(
        "生图配置",
        row("全局开关", s.switch),
        row("并发上限", s.parallel),
        row("排队上限", s.queue),
        row("白名单群数", s.groups),
        node("p", "muted", "从磁盘读取。实时排队和运行数量以 Bot 的 /admin services 为准。"),
      ),
      m
        ? panel(
            "归档状态",
            row("PostgreSQL", span("good dot", "只读连接正常")),
            row("历史 Bot 账号", m.bots.join("、") || "暂无"),
            row("原图总量", `${m.originals} 张 · ${bytes(m.size)}`),
            row("最近任务更新", time(m.latest)),
            row("已过期任务", m.expired),
          )
        : panel("归档状态", "无法连接 PostgreSQL"),
    );
  }
  if (tab === "jobs" && m) {
    $("metrics").replaceChildren(
      ...[
        ["全部任务", m.jobs, ""],
        ["待确认", m.pending, "awaiting_confirmation"],
        ["生成中", m.generating, "generating"],
        ["失败或结果未知", m.issues, "issues"],
      ].map(([label, value, filter]) =>
        button("metric", () => reset(filter), span("muted", label), node("strong", "", value)),
      ),
    );
  }
}
function picture(url, alt) {
  const img = node("img");
  img.alt = alt;
  img.loading = "lazy";
  img.decoding = "async";
  img.onerror = () => img.replaceWith(span("", "预览不可用"));
  img.src = url;
  return img;
}
const path = (job, asset = { role: "original", position: 0 }) => `/${job.id}/${asset.role}/${asset.position}`;
function card(job, i) {
  const photo = div("photo");
  if (hidden) photo.append("预览已隐藏");
  else photo.append(picture("/thumb" + path(job), "已归档图片"));
  const caption = div(
    "row meta caption",
    span(
      job.state === "succeeded" ? "good" : "warn",
      job.state === "succeeded"
        ? job.diff_id
          ? "对比组 · 已生成"
          : "已生成"
        : states[job.state] + " · 有原图",
    ),
    span("size", `${job.width} × ${job.height}`),
  );
  const info = div(
    "info",
    div("clip prompt", hidden ? "#" + job.id.slice(0, 8) : job.prompt || "无提示词"),
    caption,
    div(
      "row meta",
      span("provider " + job.provider, modelName(job.provider)),
      span("when", time(job.finished_at || job.updated_at, true)),
    ),
  );
  return button("card", () => show(i), photo, info);
}
function task(job, i) {
  return button(
    "task",
    () => show(i),
    span("mono", "#" + job.id.slice(0, 8)),
    div(
      "clip",
      hidden ? "内容已隐藏" : job.prompt || "无提示词",
      div("muted clip", job.model || "未记录模型", job.width ? " · 有原图" : ""),
    ),
    span("", modelName(job.provider)),
    status(job),
    span("muted", time(job.created_at)),
  );
}
function render(data) {
  page = data.page;
  items = data.items;
  const gallery = tab === "gallery";
  $("found").textContent = `共 ${data.total} ${gallery ? "张" : "项"}`;
  const list = $("results");
  list.className = gallery ? "grid" : "list";
  list.replaceChildren();
  if (!items.length) {
    list.className = "empty";
    list.append("没有符合条件的记录");
  } else {
    if (!gallery)
      list.append(
        div(
          "task head",
          ...["任务号", "提示词 / 模型", "通道", "任务状态", "创建时间"].map((x) => span("", x)),
        ),
      );
    list.append(...items.map(gallery ? card : task));
  }
  $("privacy").textContent = hidden ? "显示预览" : "隐藏预览";
  $("privacy").setAttribute("aria-pressed", String(hidden));
  $("pager").hidden = data.total <= data.limit;
  $("prev").disabled = page === 1;
  $("next").disabled = page * data.limit >= data.total;
  $("page").textContent = `${page} / ${Math.ceil(data.total / data.limit)}`;
}
let previous = "",
  currentPage;
async function refresh(force = true) {
  const request = ++version;
  const params = new URLSearchParams({ view: tab, page });
  for (const f of fields) if ($(f).value) params.set(f, $(f).value);
  $("reset").hidden = !fields.some((f) => $(f).value);
  $("updated").textContent = "同步中…";
  try {
    const summary = await get("/api/overview");
    if (request !== version) return;
    overview(summary);
    if (!summary.stats) throw new Error("归档离线");
    if (tab !== "account") {
      const data = await get("/api/jobs?" + params);
      if (request !== version || $("dialog").open) return;
      const signature = JSON.stringify(data);
      currentPage = data;
      if (force || signature !== previous) render(data);
      previous = signature;
    }
    $("updated").textContent = "更新于 " + new Date().toLocaleTimeString("zh-CN", { hour12: false });
    $("error").hidden = true;
  } catch {
    if (request !== version) return;
    $("updated").textContent = "更新失败";
    $("error").hidden = false;
    $("error").textContent = "无法刷新数据，请检查绘图配置和 PostgreSQL 连接后点击刷新。";
    if (force) {
      $("results").replaceChildren();
      $("pager").hidden = true;
      $("found").textContent = "暂无数据";
      previous = "";
      currentPage = null;
    }
  }
}
function requestInfo(step) {
  const a = step.audit;
  const box = node("details", "audit");
  const label = a.decision === "pass" ? "审核通过" : a.decision === "nsfw" ? "已拦截" : "请求详情";
  box.append(node("summary", a.decision === "nsfw" ? "bad" : "", label + " · 查看原文"));
  function block(title, text, mono = false) {
    if (typeof text === "string" && text.trim())
      box.append(node("h4", "", title), node("p", mono ? "mono" : "", text));
  }
  block("审核理由", a.reason);
  block("本次输入", a.input);
  if (a.thought) block("思考文本 · 模型返回", a.thought);
  else if (a.summary?.length) block("思考摘要 · 模型返回", a.summary.join("\n"));
  else
    box.append(
      div("muted", a.thinking === "disabled" ? "本次请求未开启思考模式。" : "该请求未归档可读的思考文本。"),
    );
  if (a.effort) box.append(div("muted", "推理强度：" + a.effort));
  const output = a.text || a.messages?.join("");
  block("模型最终输出", output);
  if (a.tool) block("工具调用 · " + a.tool, a.arguments, true);
  if (a.rewrite && a.rewrite !== output?.trim()) block("归档润色结果", a.rewrite);
  if (!output && !a.tool && !a.rewrite && !a.reason) box.append(div("muted", "没有可用的模型输出。"));
  return box;
}
function compare(job) {
  const grid = div("comparison");
  for (const peer of job.comparison) {
    const title = modelName(peer.provider);
    const photo = div("peer-image", peer.width ? picture("/image" + path(peer), title) : status(peer));
    const label = peer.width ? `${peer.width} × ${peer.height}` : "暂无原图";
    const cost = peer.seconds == null ? "" : ` · ${peer.seconds} 秒`;
    const card = button(
      "peer",
      () => show(selected, peer.id, true),
      photo,
      div("row", node("strong", "provider " + peer.provider, title), status(peer)),
      div("clip muted", peer.model || "模型未记录"),
      div("muted", label + cost),
      div("muted", `#${peer.id.slice(0, 8)} · 查看详情 ›`),
    );
    grid.append(card);
  }
  return div(
    "compare-page",
    node("h2", "", "同一提示词 · 多通道对比"),
    grid,
    node("h3", "", "生成提示词"),
    node("p", "", job.reviewed_prompt || job.original_prompt),
  );
}
function detail(job) {
  const info = div("details", div("row", status(job), span("muted", job.width ? "原图已归档" : "暂无原图")));
  if (job.comparison?.length > 1)
    info.append(button("see-peers", () => show(selected, job.id), "并排对比同组图片"));
  const layout = div("split");
  if (job.assets.length) {
    const viewer = div("viewer"),
      strip = div("strip"),
      meta = div("muted"),
      download = node("a", "", "下载原图");
    download.download = "";
    layout.append(div("stage", viewer, strip));
    info.append(node("h3", "", "当前图片"), meta, download);
    const assets = job.assets.sort((a, b) => Number(b.role === "original") - Number(a.role === "original"));
    function choose(asset, i) {
      [...strip.children].forEach((btn, n) => btn.setAttribute("aria-pressed", String(i === n)));
      const label = roles[asset.role];
      viewer.replaceChildren(picture("/image" + path(job, asset), label));
      meta.textContent = `${label} · ${asset.width} × ${asset.height} · ${bytes(asset.bytes)} · ${asset.media_type.slice(6).toUpperCase()}`;
      download.href = "/download" + path(job, asset);
      download.textContent = "下载" + label;
    }
    assets.forEach((asset, i) =>
      strip.append(
        button(
          "",
          () => choose(asset, i),
          picture("/thumb" + path(job, asset), ""),
          roles[asset.role] + (asset.role === "reference" ? " " + (asset.position + 1) : ""),
        ),
      ),
    );
    choose(assets[0], 0);
  } else layout.classList.add("textonly");
  info.append(
    row("通道", modelName(job.provider)),
    row("模型", job.model || "未记录"),
    row("创建时间", time(job.created_at)),
    row("最后更新", time(job.updated_at)),
  );
  if (job.finished_at) info.append(row("生成请求结束", time(job.finished_at)));
  if (job.seconds != null) info.append(row("生成耗时", job.seconds + " 秒"));
  if (job.generation_attempt) info.append(row("重试次数", job.generation_attempt));
  if (["expired", "awaiting_confirmation"].includes(job.state))
    info.append(row("确认期限", time(job.expires_at)));
  if (job.width) info.append(row("回图状态", "未记录送达回执"));
  info.append(
    row("发起人 QQ", job.sender_id),
    job.room_id.startsWith("-") ? row("群号", job.room_id.slice(1)) : row("会话编号", job.room_id),
    row("Bot QQ", job.account),
    node("h3", "", "原始提示词"),
    node("p", "", job.original_prompt || "未记录"),
  );
  if (job.reviewed_prompt && job.reviewed_prompt !== job.original_prompt)
    info.append(node("h3", "", "审核后提示词"), node("p", "", job.reviewed_prompt));
  if (job.steps.length) {
    const steps = div("steps");
    for (const step of job.steps) {
      const label =
        (stages[step.stage] || step.stage) +
        (step.generation_attempt ? " · 重试 " + step.generation_attempt : "");
      steps.append(
        div(
          "",
          div("row", label, status(step)),
          div(
            "muted",
            `${time(step.started_at, true)} · ${modelName(step.provider)} / ${step.model}` +
              (step.http_status ? ` · HTTP ${step.http_status}` : ""),
          ),
          step.error_code ? div("bad", step.error_code) : "",
          step.audit ? requestInfo(step) : "",
        ),
      );
    }
    info.append(node("h3", "", "请求时间线"), steps);
  }
  layout.append(info);
  return layout;
}
async function show(i, id, individual = false) {
  if (!items[i]) return;
  selected = i;
  const ident = id || items[i].id,
    request = ++detailVersion;
  $("detailTitle").textContent = "任务 #" + ident.slice(0, 8);
  $("back").disabled = !i;
  $("forward").disabled = i === items.length - 1;
  $("detail").replaceChildren(div("empty", "正在读取详情…"));
  if (!$("dialog").open) $("dialog").showModal();
  try {
    const data = await get("/api/job/" + ident);
    if (detailVersion !== request) return;
    if (!individual && data.comparison?.length > 1) {
      $("detailTitle").textContent = "对比组 #" + data.diff_id.slice(0, 8);
      $("detail").replaceChildren(compare(data));
    } else $("detail").replaceChildren(detail(data));
  } catch {
    if (detailVersion === request)
      $("detail").replaceChildren(div("empty", "任务详情加载失败，请稍后再试。"));
  }
}
function reset(filter = "") {
  clearTimeout(timer);
  for (const key of fields) $(key).value = "";
  $("state").value = filter;
  page = 1;
  refresh();
}
function switchTab(to) {
  tab = to;
  $("title").textContent = tabs[to];
  for (const btn of document.querySelectorAll("[data-tab]")) {
    if (btn.dataset.tab === to) btn.setAttribute("aria-current", "page");
    else btn.removeAttribute("aria-current");
  }
  $("library").hidden = to === "account";
  $("account").hidden = to !== "account";
  $("metrics").hidden = to !== "jobs";
  $("sort").textContent = to === "gallery" ? "最新生成优先" : "最新创建优先";
  const options =
    to === "gallery"
      ? { unusual: "有图但未成功", succeeded: "已成功" }
      : { ...states, issues: "失败或结果未知" };
  delete options.started;
  options.diff = "对比任务";
  $("state").replaceChildren(
    new Option("全部状态", ""),
    ...Object.entries(options).map(([k, v]) => new Option(v, k)),
  );
  $("results").replaceChildren();
  currentPage = null;
  $("pager").hidden = true;
  $("found").textContent = "正在读取…";
  reset();
}
for (const btn of document.querySelectorAll("[data-tab]")) btn.onclick = () => switchTab(btn.dataset.tab);
for (const id of ["provider", "days", "state"])
  $(id).onchange = () => {
    page = 1;
    refresh();
  };
$("q").oninput = () => {
  clearTimeout(timer);
  timer = setTimeout(() => {
    page = 1;
    refresh();
  }, 300);
};
$("reset").onclick = () => reset();
$("refresh").onclick = () => refresh();
$("identity").onclick = () => switchTab("account");
$("privacy").onclick = () => {
  hidden = !hidden;
  if (currentPage) render(currentPage);
  localStorage.setItem("hidden", hidden ? "1" : "0");
};
for (const id of ["prev", "next"])
  $(id).onclick = () => {
    page += id === "prev" ? -1 : 1;
    window.scrollTo(0, 0);
    refresh();
  };
$("back").onclick = () => show(selected - 1);
$("forward").onclick = () => show(selected + 1);
$("close").onclick = () => $("dialog").close();
$("dialog").onclose = () => {
  detailVersion++;
  $("detail").replaceChildren();
};
$("dialog").onkeydown = (e) => {
  if (e.key === "ArrowLeft") show(selected - 1);
  if (e.key === "ArrowRight") show(selected + 1);
};
switchTab("gallery");
setInterval(() => {
  if (!document.hidden && !$("dialog").open) refresh(false);
}, 30000);
