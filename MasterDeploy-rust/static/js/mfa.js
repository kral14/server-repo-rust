function openMfa() {
    if(document.getElementById('mfa-dialog')) return;
    const d=document.createElement('dialog');
    d.id='mfa-dialog';
    d.style.cssText='width:min(420px,94vw);max-height:90vh;overflow:auto;background:#111827;color:#eef2ff;border:1px solid #46546b;border-radius:18px;padding:24px';
    d.innerHTML=`<h2 style="margin:0 0 14px">İki mərhələli giriş</h2>
        <p id="mfa-info" role="status" style="line-height:1.5"></p>
        <div id="mfa-content"></div>
        <p role="alert" style="color:#fda4af"></p>
        <button type="button" class="btn btn-secondary">Bağla</button>`;
    const info=d.querySelector('#mfa-info'), area=d.querySelector('#mfa-content'), error=d.querySelector('[role=alert]');
    const close=d.querySelector('button');
    close.onclick=()=>d.close();
    d.onclose=()=>d.remove();
    d.onkeydown=e=>e.stopPropagation();
    document.body.append(d);
    d.showModal();
    async function submit(body){
        error.textContent='';
        close.disabled=true;
        d.oncancel=e=>e.preventDefault();
        const button=area.querySelector('button');
        if(button)button.disabled=true;
        try{
            const res=await fetch('/api/auth/mfa',{method:'POST',headers:{'Content-Type':'application/json','X-MD-CSRF':'1'},body:JSON.stringify(body),cache:'no-store'});
            const data=await res.json();
            if(!res.ok)throw new Error(data.error||'Təsdiq alınmadı');
            area.replaceChildren();
            if(data.active){info.textContent='2FA aktivdir. Giriş üçün parol və Authenticator kodu tələb olunur.';return;}
            if(data.codes){
                info.textContent='2FA aktivdir. Bu 8 bərpa kodunu indi təhlükəsiz yerdə saxla. Hər kod bir dəfə işləyir və təkrar göstərilmir.';
                const pre=document.createElement('pre');
                pre.style.cssText='white-space:pre-wrap;overflow-wrap:anywhere;user-select:text;font-size:13px;line-height:1.8';
                pre.textContent=data.codes.join('\n');
                area.append(pre);
                close.textContent='Kodları saxladım';
                return;
            }
            const otp=!!data.qr;
            info.textContent=otp?'Authenticator tətbiqində QR kodu oxut və 10 dəqiqə ərzində 6 rəqəmli kodu daxil et.':'Authenticator tətbiqini hazırla və mövcud admin parolunu təsdiqlə.';
            if(otp){
                const img=new Image();
                img.alt='2FA QR';
                img.style.cssText='display:block;margin:12px auto;width:210px;max-width:100%;background:white;padding:8px';
                img.src='data:image/png;base64,'+data.qr;
                const manual=document.createElement('details');
                manual.innerHTML='<summary>Əl ilə daxil etmək üçün açar</summary><code style="overflow-wrap:anywhere;user-select:text"></code>';
                manual.querySelector('code').textContent=data.key;
                area.append(img,manual);
            }
            const form=document.createElement('form');
            form.innerHTML='<input id="mfa-input" required style="width:100%;padding:10px;margin:14px 0"><button class="btn btn-primary" type="submit"></button>';
            const field=form.querySelector('input');
            field.type=otp?'text':'password';
            field.autocomplete=otp?'one-time-code':'current-password';
            field.placeholder=otp?'6 rəqəmli kod':'Admin parolu';
            if(otp){field.inputMode='numeric';field.pattern='[0-9]{6}';}
            form.querySelector('button').textContent=otp?'2FA aktivləşdir':'QR kod yarat';
            form.onsubmit=e=>{e.preventDefault();submit(otp?{code:field.value}:{password:field.value});field.value='';};
            area.append(form);
            field.focus();
        }catch(e){error.textContent=e.message;}
        finally{close.disabled=false;d.oncancel=null;if(button)button.disabled=false;}
    }
    submit({});
}

