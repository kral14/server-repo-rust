window.loadDatabaseBackups = async function (create = false) {
    const button = document.getElementById('backup-create');
    if (!button || button.disabled) return;
    const status = document.getElementById('backup-status');
    const history = document.getElementById('backup-history');
    const tr = (key, fallback) => window.mdI18n?.t(key) || fallback;
    button.disabled = true;
    button.setAttribute('aria-busy','true');
    status.textContent = tr('backup.loading', 'Gözləyin…');
    try {
        const response = await fetch('/api/system/backups', { method: create ? 'POST' : 'GET' });
        if (response.status === 507) {
            status.textContent = tr('backup.limit', '10 ehtiyat nüsxə həddinə çatılıb.');
            return;
        }
        if (response.status === 409) {
            status.textContent = tr('backup.busy', 'Ehtiyat nüsxə artıq hazırlanır.');
            return;
        }
        if (!response.ok) throw new Error('Backup request failed');
        const backups = await response.json();
        history.replaceChildren(...backups.map(backup => {
            const item = document.createElement('li');
            const date = new Date(backup.created_at * 1000).toLocaleString(document.documentElement.lang);
            const size = (backup.size_bytes / 1024).toLocaleString(document.documentElement.lang);
            item.textContent = `${date} · ${size} KiB · ${backup.name}`;
            return item;
        }));
        status.textContent = create ? tr('backup.created', 'Ehtiyat nüsxə yaradıldı.')
            : backups.length ? '' : tr('backup.empty', 'Hələ ehtiyat nüsxə yoxdur.');
    } catch {
        status.textContent = tr('backup.failed', 'Ehtiyat nüsxə əməliyyatı uğursuz oldu.');
    } finally {
        button.disabled = false;
        button.removeAttribute('aria-busy');
    }
};
