"use strict";
const $ = (id) => document.getElementById(id);
const labels = { queued: "排队中", claimed: "执行中", completed: "已完成", failed: "失败", blocked: "已阻塞" };
const cards = new Map();
let snapshot = null;
let selected = null;

function element(tag, className, text) {
  const item = document.createElement(tag);
  item.className = className;
  if (text !== undefined) item.textContent = text;
  return item;
}

function nameOf(task) {
  const line = task.instruction.split("\n", 1)[0];
  return /^Task \[([^\]]+)\]$/.exec(line)?.[1] || line || `任务 #${task.id}`;
}

function status(task) {
  return element("span", `status ${Object.hasOwn(labels, task.status) ? task.status : "unknown"}`, labels[task.status] || task.status);
}

function showDetails(id) {
  selected = id;
  const task = snapshot?.nodes.find((node) => node.id === id);
  $("details").hidden = !task;
  $("placeholder").hidden = Boolean(task);
  cards.forEach((card, taskId) => card.setAttribute("aria-pressed", String(taskId === id)));
  if (!task) return;
  $("node-title").textContent = nameOf(task);
  $("metadata").replaceChildren(element("span", "role", `#${task.id} · ${task.agent}`), status(task));
  $("instruction").textContent = task.instruction;
  $("result").textContent = task.result ?? "尚无结果";
  $("parents").replaceChildren();
  if (!task.parents.length) $("parents").textContent = "无";
  for (const id of task.parents) {
    const button = element("button", "parent", `#${id}`);
    button.onclick = () => { showDetails(id); cards.get(id)?.focus(); };
    $("parents").append(button);
  }
}

function drawEdges() {
  if (!snapshot || $("graph").hidden) return;
  const canvas = $("edges");
  const graph = $("graph").getBoundingClientRect();
  const scale = window.devicePixelRatio || 1;
  const width = Math.ceil(graph.width), height = Math.ceil(graph.height);
  if (canvas.width !== Math.round(width * scale) || canvas.height !== Math.round(height * scale)) {
    canvas.width = Math.round(width * scale); canvas.height = Math.round(height * scale);
  }
  canvas.style.width = width + "px"; canvas.style.height = height + "px";
  const ctx = canvas.getContext("2d");
  ctx.setTransform(scale, 0, 0, scale, 0, 0); ctx.clearRect(0, 0, width, height);
  ctx.strokeStyle = "#788f79"; ctx.lineWidth = 1.5;
  for (const node of snapshot.nodes) {
    const target = cards.get(node.id).getBoundingClientRect();
    for (const id of node.parents) {
      const from = cards.get(id)?.getBoundingClientRect();
      if (!from) continue;
      const x1 = from.right - graph.left, y1 = from.top + from.height / 2 - graph.top;
      const x2 = target.left - graph.left, y2 = target.top + target.height / 2 - graph.top;
      const mid = (x1 + x2) / 2;
      ctx.beginPath(); ctx.moveTo(x1, y1); ctx.bezierCurveTo(mid, y1, mid, y2, x2, y2); ctx.stroke();
    }
  }
}

function render(next) {
  if (snapshot?.path !== next.path) selected = null;
  snapshot = next;
  const nodes = next.nodes;
  $("path").textContent = next.path;
  $("counts").textContent = `${nodes.filter((n) => n.status === "completed").length} / ${nodes.length} 已完成`;
  $("refresh").disabled = false;
  $("empty").hidden = nodes.length > 0;
  if (!nodes.length) {
    $("empty").querySelector("h2").textContent = "暂无任务";
    $("empty").querySelector("p").textContent = "提交任务后，点击刷新查看。";
  }
  $("graph").hidden = !nodes.length;
  $("stages").replaceChildren(); cards.clear();
  let remaining = [...nodes];
  while (remaining.length) {
    const ready = remaining.filter((n) => n.parents.every((p) => cards.has(p)));
    const layer = ready.length ? ready : remaining;
    const stage = element("div", "stage");
    for (const node of layer) {
      const card = element("button", "card");
      card.append(element("span", "role", `#${node.id} · ${node.agent}`), element("span", "node-name", nameOf(node)), status(node));
      card.onclick = () => showDetails(node.id);
      cards.set(node.id, card);
      stage.append(card);
    }
    $("stages").append(stage);
    remaining = remaining.filter((n) => !cards.has(n.id));
  }
  showDetails(cards.has(selected) ? selected : nodes[0]?.id);
  requestAnimationFrame(drawEdges);
}

async function request(command) {
  $("open").disabled = true; $("refresh").disabled = true; $("message").hidden = true;
  try {
    const data = await window.__TAURI__.core.invoke(command);
    if (data) render(data);
  } catch (error) {
    $("message").textContent = `无法读取运行记录 · ${error}`;
    $("message").hidden = false;
  } finally {
    $("open").disabled = false; $("refresh").disabled = !snapshot;
  }
}
$("open").onclick = () => request("open_run");
$("refresh").onclick = () => request("refresh_run");
new ResizeObserver(drawEdges).observe($("graph"));
request("refresh_run");
