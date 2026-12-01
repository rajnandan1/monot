(() => {
  const live = document.getElementById('live');
  for (const button of document.querySelectorAll('.copy')) {
    let timer;
    button.addEventListener('click', async () => {
      const code = button.closest('[data-copy-root]').querySelector('code');
      let copied = true;
      try {
        await navigator.clipboard.writeText(code.textContent);
      } catch {
        copied = false;
      }
      button.querySelector('.copy-b').textContent = copied ? 'copied' : 'failed: copy by hand';
      button.toggleAttribute('data-failed', !copied);
      button.dataset.copied = '';
      if (live) live.textContent = copied ? 'copied' : 'copy failed: select the text and copy it by hand';
      clearTimeout(timer);
      timer = setTimeout(() => {
        delete button.dataset.copied;
        if (live) live.textContent = '';
      }, copied ? 1600 : 4000);
    });
  }

  for (const list of document.querySelectorAll('[role="tablist"]')) {
    const tabs = [...list.querySelectorAll('[role="tab"]')];
    const select = (tab, focus) => {
      for (const t of tabs) {
        const on = t === tab;
        t.setAttribute('aria-selected', String(on));
        t.tabIndex = on ? 0 : -1;
        document.getElementById(t.getAttribute('aria-controls')).hidden = !on;
      }
      if (focus) tab.focus();
    };
    tabs.forEach((tab, i) => {
      tab.addEventListener('click', () => select(tab, false));
      tab.addEventListener('keydown', (e) => {
        const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key];
        if (e.key === 'Home' || e.key === 'End' || step) {
          e.preventDefault();
          const next = e.key === 'Home' ? 0 : e.key === 'End' ? tabs.length - 1 : (i + step + tabs.length) % tabs.length;
          select(tabs[next], true);
        }
      });
    });
    if (tabs.length) select(tabs[0], false);
  }

  const starSlots = document.querySelectorAll('[data-stars]');
  if (!starSlots.length) return;
  const show = (n) => {
    const text = n >= 1000 ? (n / 1000).toFixed(1).replace(/\.0$/, '') + 'k' : String(n);
    for (const slot of starSlots) {
      slot.textContent = '★ ' + text;
      const label = document.createElement('span');
      label.className = 'sr-only';
      label.textContent = ' stars';
      slot.append(label);
    }
  };
  const KEY = 'monot-stars';
  try {
    const cached = JSON.parse(localStorage.getItem(KEY));
    if (cached && Date.now() - cached.at < 3600000) return show(cached.n);
  } catch {}
  fetch('https://api.github.com/repos/rajnandan1/monot')
    .then((r) => (r.ok ? r.json() : Promise.reject()))
    .then((repo) => {
      const n = repo.stargazers_count;
      if (typeof n !== 'number') return;
      try { localStorage.setItem(KEY, JSON.stringify({ n, at: Date.now() })); } catch {}
      show(n);
    })
    .catch(() => {});
})();
