// --- SSH Keys Management UI JS Logic ---
// --- SSH Keys Management UI JS Logic (Modularized in keys_tokens.js) ---

async function loadSshKeysDropdown(dropdownId, selectValue = null) {
    const select = document.getElementById(dropdownId);
    if (!select) return;

    try {
        const res = await fetch('/api/ssh-keys');
        const keys = res.ok ? await res.json() : [];
        
        select.replaceChildren(
            new Option('-- Qlobal SSH Açarından İstifadə Etmə (Əllə Yaz) --', ''),
            ...keys.map(k => new Option('🔑 ' + k.name, k.id, false, selectValue === k.id))
        );

        const wrapperId = dropdownId === 'srv-key-id' ? 'srv-key-wrapper' : 'edit-srv-key-wrapper';
        handleServerKeySelect(dropdownId, wrapperId);
    } catch (e) {
        console.error("Failed to load SSH keys for dropdown", e);
    }
}

function handleServerKeySelect(selectId, wrapperId) {
    const select = document.getElementById(selectId);
    const wrapper = document.getElementById(wrapperId);
    if (!select || !wrapper) return;

    if (select.value && select.value !== "") {
        wrapper.style.display = 'none';
        const textarea = wrapper.querySelector('textarea');
        if (textarea) textarea.removeAttribute('required');
    } else {
        wrapper.style.display = 'block';
        const textarea = wrapper.querySelector('textarea');
        if (textarea && selectId !== 'edit-srv-key-id') textarea.setAttribute('required', 'true');
    }
}

function copyTextToClipboard(text, label) {
    navigator.clipboard.writeText(text).then(() => {
        showToast(`"${label}" müvəffəqiyyətlə kopyalandı!`, 'success');
    }).catch(err => {
        showToast('Kopyalamaq mümkün olmadı: ' + err, 'error');
    });
}
