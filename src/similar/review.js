const el = id => document.getElementById(id);
const element = (tag, text) => Object.assign(document.createElement(tag), { textContent: text });
const webUrl = value => {
    try {
        const url = new URL(value);
        if (["http:", "https:"].includes(url.protocol)) return url.href;
    } catch {}
};

async function start() {
    const response = await fetch("/data");
    if (!response.ok) throw new Error("无法读取候选列表");
    const { items, submit } = await response.json();
    const choices = items.map(() => null);
    let page = 0;

    function choose(index) {
        choices[page] = index;
        show(page + 1);
    }

    function show(index) {
        page = index;
        const summary = page === items.length;
        el("compare").hidden = summary;
        el("summary").hidden = !summary;
        el("prev").disabled = page === 0;
        el("next").hidden = summary;
        el("list").hidden = summary;
        el("progress").textContent = summary ? "核对选择" : `${page + 1} / ${items.length}`;
        if (summary) {
            el("choices").replaceChildren(...items.map(({ path }, i) => {
                const row = element("li", path + " · ");
                const choice = choices[i];
                const edit = element("button", choice === null ? "保留本地图" : `替换为备选 ${choice + 1}`);
                edit.onclick = () => show(i);
                row.append(edit);
                return row;
            }));
        } else {
            const item = items[page];
            el("source").src = "/image/" + page;
            el("path").textContent = item.path;
            el("size").textContent = item.size;
            el("keep").setAttribute("aria-pressed", choices[page] === null);
            el("candidates").replaceChildren(...item.candidates.map((candidate, i) => {
                const card = element("article", "");
                card.toggleAttribute("data-selected", choices[page] === i);
                const title = element("h3", `备选 ${i + 1}`);
                const preview = document.createElement("img");
                preview.alt = title.textContent;
                const src = webUrl(candidate.preview);
                if (src) preview.src = src;
                const score = typeof candidate.score !== "number" ? "相似度未知" : `${candidate.score.toFixed(2)}%`;
                card.append(title, preview, element("p", score + " · " + candidate.size));
                const post = webUrl(candidate.post);
                if (post) {
                    const link = element("a", "图片页面");
                    Object.assign(link, { href: post, target: "_blank", rel: "noreferrer" });
                    card.append(link);
                }
                const button = element("button", "使用这张");
                button.setAttribute("aria-pressed", choices[page] === i);
                button.onclick = () => choose(i);
                const actions = element("p", "");
                actions.append(button);
                card.append(actions);
                return card;
            }));
        }
        window.scrollTo(0, 0);
    }

    el("prev").onclick = () => show(page - 1);
    el("next").onclick = () => show(page + 1);
    el("list").onclick = () => show(items.length);
    el("keep").onclick = () => choose(null);
    el("finish").onclick = async () => {
        el("finish").disabled = true;
        try {
            const result = await fetch(submit, { method: "POST", body: JSON.stringify(choices) });
            if (!result.ok) throw new Error("提交失败，请重试");
            document.querySelector("nav").hidden = true;
            el("summary").hidden = true;
            el("status").textContent = await result.text();
        } catch (error) {
            el("status").textContent = error.message;
            el("finish").disabled = false;
        }
    };
    show(0);
}
start().catch(error => { el("status").textContent = error.message; });
