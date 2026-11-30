(() => {
  const live = document.getElementById('live');
  for (const button of document.querySelectorAll('.copy')) {
    let timer;
    button.addEventListener('click', async () => {
      const code = button.closest('[data-copy-root]').querySelector('code');
      try {
        await navigator.clipboard.writeText(code.textContent);
      } catch {
        return;
      }
      button.dataset.copied = '';
      if (live) live.textContent = 'copied';
      clearTimeout(timer);
      timer = setTimeout(() => {
        delete button.dataset.copied;
        if (live) live.textContent = '';
      }, 1600);
    });
  }

  const tabs = [...document.querySelectorAll('.rail-tab')];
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
})();
