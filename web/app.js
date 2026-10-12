const railTabs = document.querySelectorAll(".rail-tab");
const agentViews = document.querySelectorAll(".agent-view");
const agentRows = document.querySelectorAll(".agent-row");
const detail = document.querySelector("#agent-detail");

const agentDetails = {
  root: { avatar: "A", className: "root", name: "root", subtitle: "当前会话 · Session active", state: "运行中", queue: "1 条消息", result: "—", timeline: ["消息已接受", "进入队列", "执行中"] },
  alice: { avatar: "A", className: "violet", name: "Alice", subtitle: "review · Session idle", state: "空闲", queue: "0 条消息", result: "Stopped", timeline: ["消息已接受", "执行完成", "已发送结果"] },
  bob: { avatar: "B", className: "amber", name: "Bob", subtitle: "explore · Session active", state: "运行中", queue: "1 条消息", result: "—", timeline: ["消息已接受", "进入队列", "执行中"] },
};

function renderDetail(id) {
  const data = agentDetails[id] || agentDetails.root;
  const stages = [...data.timeline, "等待消费"];
  detail.innerHTML = `<div class="detail-heading"><span class="agent-avatar ${data.className}">${data.avatar}</span><div><strong>${data.name}</strong><small>${data.subtitle}</small></div><button class="icon-button" type="button" aria-label="关闭代理详情">×</button></div><div class="detail-stats"><div><span>状态</span><strong class="${data.state === "运行中" ? "text-running" : ""}">${data.state}</strong></div><div><span>队列</span><strong>${data.queue}</strong></div><div><span>最后结果</span><strong>${data.result}</strong></div></div><div class="timeline">${stages.map((stage, index) => `<div class="timeline-item ${index < stages.length - 1 ? "complete" : "pending"} ${stage === "执行中" ? "active" : ""}"><span class="timeline-dot"></span><div><strong>${stage}</strong><small>${index === 0 ? "根会话 → " + data.name + " · 刚刚" : index === 1 ? "FIFO acceptance boundary" : stage === "执行中" ? "profile execution · live" : "完成后由 wait_agent 读取"}</small></div></div>`).join("")}</div>`;
}

railTabs.forEach((tab) => {
  tab.addEventListener("click", () => {
    railTabs.forEach((item) => {
      const selected = item === tab;
      item.classList.toggle("active", selected);
      item.setAttribute("aria-selected", String(selected));
    });
    agentViews.forEach((view) => view.classList.toggle("hidden", view.dataset.view !== tab.dataset.tab));
  });
});

agentRows.forEach((row) => row.addEventListener("click", () => {
  agentRows.forEach((item) => item.classList.toggle("selected", item === row));
  renderDetail(row.dataset.agent);
}));

document.querySelector("#composer").addEventListener("submit", (event) => {
  event.preventDefault();
  const textarea = event.currentTarget.querySelector("textarea");
  if (!textarea.value.trim()) return;
  const body = document.querySelector(".conversation-scroll");
  const article = document.createElement("article");
  article.className = "message user-message";
  article.innerHTML = `<div class="avatar user-avatar">你</div><div class="message-body"><div class="message-label">你 <time>刚刚</time></div><p></p></div>`;
  article.querySelector("p").textContent = textarea.value.trim();
  body.append(article);
  article.scrollIntoView({ behavior: "smooth", block: "center" });
  textarea.value = "";
});
