// PromptScope docs: theme toggle, copy buttons, mobile menu, sidebar highlight.
(function () {
  const root = document.documentElement;

  // Theme: saved choice, else the system preference. The inline script in <head> sets it first
  // to avoid a flash; this wires up the button.
  const toggle = document.querySelector("[data-theme-toggle]");
  if (toggle) {
    toggle.addEventListener("click", () => {
      const next = root.dataset.theme === "light" ? "dark" : "light";
      root.dataset.theme = next;
      try { localStorage.setItem("ps-theme", next); } catch (_) {}
      toggle.setAttribute("aria-label", next === "light" ? "Switch to dark theme" : "Switch to light theme");
    });
    toggle.setAttribute("aria-label", root.dataset.theme === "light" ? "Switch to dark theme" : "Switch to light theme");
  }

  // Mobile menu.
  const menuBtn = document.querySelector("[data-menu]");
  const nav = document.querySelector(".nav");
  if (menuBtn && nav) {
    menuBtn.addEventListener("click", () => {
      const open = nav.classList.toggle("open");
      menuBtn.setAttribute("aria-expanded", String(open));
    });
  }

  // Copy buttons on code blocks.
  document.querySelectorAll(".code").forEach((block) => {
    const btn = block.querySelector(".copy-btn");
    const pre = block.querySelector("pre");
    if (!btn || !pre) return;
    btn.addEventListener("click", async () => {
      // Skip comment spans so "# ..." notes aren't pasted into a shell.
      const clone = pre.cloneNode(true);
      clone.querySelectorAll(".c-cmt").forEach((c) => c.remove());
      const text = clone.textContent.replace(/[ \t]+$/gm, "").trim();
      try {
        await navigator.clipboard.writeText(text);
      } catch (_) {
        const ta = document.createElement("textarea");
        ta.value = text;
        document.body.appendChild(ta);
        ta.select();
        document.execCommand("copy");
        ta.remove();
      }
      btn.textContent = "Copied";
      btn.classList.add("copied");
      setTimeout(() => { btn.textContent = "Copy"; btn.classList.remove("copied"); }, 1600);
    });
  });

  // Highlight the sidebar link for the section in view.
  const links = Array.from(document.querySelectorAll(".sidebar a[href^='#']"));
  if (links.length && "IntersectionObserver" in window) {
    const byId = new Map(links.map((a) => [a.getAttribute("href").slice(1), a]));
    const sections = Array.from(byId.keys()).map((id) => document.getElementById(id)).filter(Boolean);
    const visible = new Set();
    const update = () => {
      const first = sections.find((s) => visible.has(s.id)) || null;
      links.forEach((a) => a.classList.remove("active"));
      if (first) byId.get(first.id).classList.add("active");
    };
    const io = new IntersectionObserver((entries) => {
      entries.forEach((e) => (e.isIntersecting ? visible.add(e.target.id) : visible.delete(e.target.id)));
      update();
    }, { rootMargin: "-70px 0px -55% 0px" });
    sections.forEach((s) => io.observe(s));
  }
})();
