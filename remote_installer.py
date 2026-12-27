import os
import json
import subprocess
import threading
import time
import tkinter as tk
from tkinter import messagebox, scrolledtext
import urllib.request
import urllib.error

# Import GUI and colors
from installer_gui import RemoteInstallerGUI, BTN_CHECK, BTN_PREP, BTN_PANEL, BTN_ALL, BTN_REBOOT, BTN_CLEAN, ACCENT_COLOR, ENTRY_BG


def remote_panel_script(port, token="", swap=None):
    """Send only the installer and its required assets via SSH stdin."""
    import base64
    import shlex
    from pathlib import Path

    port = int(port)
    if not 1 <= port <= 65535:
        raise ValueError("Port 1–65535 aralığında olmalıdır")
    args = ""
    if swap is not None:
        size = int(swap)
        if size < 0:
            raise ValueError("Swap ölçüsü yanlışdır")
        args = f" --swap={size}"
    base = Path(__file__).resolve().parent
    deploy = "MasterDeploy-rust/deploy/"
    paths = ["install.sh", deploy+"updater/updater.py", deploy+"updater/mdupdate.service"]
    paths.extend(deploy+"public/"+name for name in (
        "controller.py", "funnel.py", "remote.py", "site.template", "include.conf"))
    lines = [
        "set -euo pipefail", "umask 077", 'stage=$(mktemp -d)',
        """trap 'rm -rf -- "$stage"' EXIT""",
        'mkdir -p "$stage"/MasterDeploy-rust/deploy/{updater,public}',
    ]
    for name in paths:
        data = (base / name).read_bytes().replace(b"\r\n", b"\n")
        encoded = base64.b64encode(data).decode("ascii")
        lines.extend([f"""base64 -d > "$stage/{name}" <<'MD_ASSET'""", encoded, "MD_ASSET"])
    prefix = ""
    auth = ""
    if token:
        if "\n" in token or "\r" in token:
            raise ValueError("Token formatı yanlışdır")
        prefix = "printf '%s\\n' " + shlex.quote(token) + " | "
        auth = " --ghcr-stdin"
    lines.append(f'{prefix}sudo -n env MASTERDEPLOY_PORT={port} bash "$stage/install.sh" '
                 f'--local --migrate --path="$stage"{args}{auth}' + ("" if token else " </dev/null"))
    return "\n".join(lines) + "\n"


class RemoteInstallerLogic:
    def __init__(self):
        self.gui = None  # GUI işə düşəndə özünü bura bağlayacaq
        self.monitoring_active = False

    def center_window(self, size_str):
        try:
            if '+' in size_str:
                self.gui.root.geometry(size_str)
                return
            w, h = map(int, size_str.split('x'))
            ws = self.gui.root.winfo_screenwidth()
            hs = self.gui.root.winfo_screenheight()
            x = (ws / 2) - (w / 2)
            y = (hs / 2) - (h / 2)
            self.gui.root.geometry(f"{w}x{h}+{int(x)}+{int(y)}")
        except:
            self.gui.root.geometry(size_str)

    def load_config(self):
        if not self.gui: return
        try:
            if os.path.exists("config.json"):
                with open("config.json", "r") as f:
                    data = json.load(f)
                    self.gui.ip_entry.insert(0, data.get("ip", ""))
                    self.gui.user_entry.delete(0, tk.END)
                    self.gui.user_entry.insert(0, data.get("user", "ubuntu"))
                    self.gui.key_entry.insert(0, data.get("key", ""))
                    
                    # Load GitHub Token
                    if hasattr(self.gui, 'token_var'):
                        self.gui.token_var.set(data.get("github_token", ""))
                    
                    swap_val = data.get("swap", "2")
                    self.gui.swap_entry.delete(0, tk.END)
                    self.gui.swap_entry.insert(0, swap_val)
                    self.gui.local_swap_entry.delete(0, tk.END)
                    self.gui.local_swap_entry.insert(0, swap_val)
                    
                    panel_val = data.get("panel_port", "3000")
                    self.gui.panel_port_entry.insert(0, panel_val)
                    self.gui.local_panel_port_entry.insert(0, panel_val)
                    
                    port_val = data.get("portainer_port", "9000")
                    self.gui.portainer_port_entry.insert(0, port_val)
                    self.gui.local_portainer_port_entry.insert(0, port_val)
                    
                    # Load always on top preference
                    always_top = data.get("always_on_top", False)
                    self.gui.always_on_top_var.set(always_top)
                    self.gui.root.attributes("-topmost", always_top)
                    
                    geom = data.get("geometry", "850x780")
                    self.center_window(geom)
            else:
                self.gui.user_entry.insert(0, "ubuntu")
                self.gui.swap_entry.insert(0, "2")
                self.gui.local_swap_entry.insert(0, "2")
                self.gui.panel_port_entry.insert(0, "3000")
                self.gui.local_panel_port_entry.insert(0, "3000")
                self.gui.portainer_port_entry.insert(0, "9000")
                self.gui.local_portainer_port_entry.insert(0, "9000")
                self.center_window("850x780")
        except:
            try: self.center_window("850x780")
            except: pass

    def save_window_geometry(self):
        if self.gui and self.gui.root.state() == "normal":
            self.save_config()

    def save_config(self):
        if not self.gui: return
        try:
            active_tab = self.gui.notebook.index(self.gui.notebook.select())
            if active_tab == 0:
                swap_val = self.gui.swap_entry.get().strip()
                panel_val = self.gui.panel_port_entry.get().strip()
                portainer_val = self.gui.portainer_port_entry.get().strip()
            else:
                swap_val = self.gui.local_swap_entry.get().strip()
                panel_val = self.gui.local_panel_port_entry.get().strip()
                portainer_val = self.gui.local_portainer_port_entry.get().strip()
                
            geom = self.gui.root.geometry()
            always_top = self.gui.always_on_top_var.get()
            token_val = self.gui.token_var.get().strip() if hasattr(self.gui, 'token_var') else ""
            
            data = {
                "ip": self.gui.ip_entry.get().strip(),
                "user": self.gui.user_entry.get().strip(),
                "key": self.gui.key_entry.get().strip(),
                "github_token": token_val,
                "swap": swap_val,
                "panel_port": panel_val,
                "portainer_port": portainer_val,
                "geometry": geom,
                "always_on_top": always_top
            }
            with open("config.json", "w") as f:
                json.dump(data, f)
        except: pass

    def copy_console(self, console_widget):
        try:
            # Əgər istifadəçi siçanla hər hansı hissəni seçibsə, yalnız onu kopyalayırıq
            text = console_widget.get("sel.first", "sel.last")
        except tk.TclError:
            # Seçim yoxdursa, bütün konsol mətnini kopyalayırıq
            text = console_widget.get("1.0", tk.END).strip()
            
        if text:
            self.gui.root.clipboard_clear()
            self.gui.root.clipboard_append(text)
            messagebox.showinfo("Kopyalandı", "Mətn panoya kopyalandı!")

    def clear_remote_console(self):
        self.gui.console_remote.delete("1.0", tk.END)

    def log_remote(self, text):
        if self.gui:
            self.gui.console_remote.insert(tk.END, text + "\n")
            self.gui.console_remote.see(tk.END)

    def log_local(self, text):
        if self.gui:
            self.gui.console_local.insert(tk.END, text + "\n")
            self.gui.console_local.see(tk.END)

    def zoom_text(self, text_widget, delta):
        try:
            current_font = text_widget.cget("font")
            if isinstance(current_font, str):
                parts = current_font.split()
                if len(parts) >= 2:
                    font_family = parts[0]
                    font_size = max(6, min(24, int(parts[1]) + delta))
                    text_widget.config(font=(font_family, font_size))
            elif isinstance(current_font, tuple) or isinstance(current_font, list):
                font_family = current_font[0]
                font_size = max(6, min(24, current_font[1] + delta))
                text_widget.config(font=(font_family, font_size))
        except: pass

    def fix_key_permissions(self, key_path):
        if os.name == 'nt' and key_path and os.path.exists(key_path):
            try:
                norm_key = os.path.normpath(key_path)
                domain = os.environ.get("USERDOMAIN", "")
                username = os.environ.get("USERNAME", "")
                identity = f"{domain}\\{username}" if domain else username
                creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
                subprocess.run(f'icacls "{norm_key}" /inheritance:r && icacls "{norm_key}" /grant:r "{identity}:F"', shell=True, capture_output=True, creationflags=creationflags)
            except: pass

    def test_connection(self, auto=False):
        if not self.gui: return
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        
        if not ip or not user or not key_path:
            if not auto: messagebox.showwarning("Xəta", "Bütün xanaları doldurun!")
            return

        self.save_config()
        self.log_remote(f"\n--- Yoxlanılır: {user}@{ip} ---")
        self.gui.btn_check.config(state=tk.DISABLED, text="Gözləyin...")
        
        def task():
            self.fix_key_permissions(key_path)
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=5", "-i", key_path, f"{user}@{ip}", "echo 'Bağlantı Uğurludur!'"]
            try:
                creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
                proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding='utf-8', errors='replace', creationflags=creationflags)
                if proc.returncode == 0:
                    self.log_remote("✅ QOŞULMA UĞURLUDUR!")
                    self.gui.root.after(0, lambda: self.gui.toggle_remote_buttons(tk.NORMAL))
                    if not auto: messagebox.showinfo("Uğurlu", "Serverə qoşulma uğurludur!")
                    self.gui.monitor_frame.pack(fill=tk.X, pady=(0, 10))
                    self.start_monitoring()
                    self.gui.root.after(100, self.check_remote_fw_status)
                    self.gui.root.after(150, lambda: self.check_remote_port_status(show_warning=False))
                else:
                    self.log_remote(f"❌ XƏTA:\n{proc.stdout}")
            except Exception as e:
                self.log_remote(f"❌ SİSTEM XƏTASI: {e}")
            self.gui.root.after(0, lambda: self.gui.btn_check.config(state=tk.NORMAL, text="🔗 Yoxla", bg=BTN_CHECK))
        
        threading.Thread(target=task, daemon=True).start()

    def start_monitoring(self):
        if self.monitoring_active: return
        self.monitoring_active = True
        
        def monitor_loop():
            while self.monitoring_active:
                ip = self.gui.ip_entry.get().strip()
                user = self.gui.user_entry.get().strip()
                key_path = self.gui.key_entry.get().strip()
                if not ip or not user or not key_path: break
                
                # Fetch Stats
                cmd = "top -bn1 | grep 'Cpu(s)' | awk '{print $2}'; free -m | awk 'NR==2{printf \"%.2fGB/%.2fGB\", $3/1024,$2/1024}'; free -m | awk 'NR==3{printf \"%.2fGB/%.2fGB\", $3/1024,$2/1024}'"
                ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=5", "-i", key_path, f"{user}@{ip}", cmd]
                creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
                proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, creationflags=creationflags)
                
                if proc.returncode == 0:
                    lines = proc.stdout.strip().split('\n')
                    if len(lines) >= 3:
                        cpu = f"🟢 CPU: {lines[0]}%"
                        ram = f"💾 RAM: {lines[1]}"
                        swap = f"🔄 SWAP: {lines[2]}"
                        self.gui.root.after(0, lambda: self.gui.lbl_cpu.config(text=cpu))
                        self.gui.root.after(0, lambda: self.gui.lbl_ram.config(text=ram))
                        self.gui.root.after(0, lambda: self.gui.lbl_swap.config(text=swap))
                time.sleep(5)
                
        threading.Thread(target=monitor_loop, daemon=True).start()

    def check_remote_fw_status(self):
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        if not ip or not user or not key_path: return

        self.gui.lbl_fw_status.config(text="Firewall: Yoxlanılır... ⏳", fg="#FFF")

        def task():
            cmd = "sudo ufw status | grep -q 'Status: active' && (sudo ufw status | grep -v '22/tcp' | grep -q 'ALLOW') && echo 'ACTIVE' || echo 'INACTIVE'"
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=5", "-i", key_path, f"{user}@{ip}", cmd]
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
            proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding='utf-8', errors='replace', creationflags=creationflags)
            
            res = proc.stdout.strip() if proc.returncode == 0 else "INACTIVE"
            if "ACTIVE" in res:
                self.gui.root.after(0, lambda: self.gui.lbl_fw_status.config(text="Firewall: Aktiv 🟢", fg="#2ECC71"))
                self.gui.root.after(0, lambda: self.gui.btn_fw_toggle.config(text="⚡ Bütün Portları Bağla", bg="#D35400"))
            else:
                self.gui.root.after(0, lambda: self.gui.lbl_fw_status.config(text="Firewall: Deaktiv 🔴", fg="#E74C3C"))
                self.gui.root.after(0, lambda: self.gui.btn_fw_toggle.config(text="⚡ İcazəli Portları Aç", bg="#27AE60"))
        
        threading.Thread(target=task, daemon=True).start()

    def toggle_remote_fw(self):
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        if not ip or not user or not key_path: return

        current_fw = self.gui.lbl_fw_status.cget("text")
        panel_port = self.gui.panel_port_entry.get().strip() or "3000"
        portainer_port = self.gui.portainer_port_entry.get().strip() or "9000"
        
        if "Aktiv" in current_fw:
            cmd = "sudo ufw reset --force && sudo ufw default deny incoming && sudo ufw default allow outgoing && sudo ufw allow 22/tcp && sudo ufw --force enable"
            msg = "⚡ Uzaq serverdə bütün portlar bağlanır (SSH xaric)..."
        else:
            cmd = (
                f"sudo ufw allow 22/tcp 2>/dev/null || true; "
                f"sudo ufw allow {panel_port}/tcp 2>/dev/null || true; "
                f"sudo ufw allow {portainer_port}/tcp 2>/dev/null || true; "
                f"sudo ufw allow 5432/tcp 2>/dev/null || true; "
                f"while sudo iptables -D DOCKER-USER -p tcp --dport 5432 -j DROP 2>/dev/null; do :; done; "
                f"while sudo iptables -D DOCKER-USER -p tcp --dport 5432 -j ACCEPT 2>/dev/null; do :; done; "
                f"sudo iptables -I DOCKER-USER 1 -p tcp --dport 5432 -j ACCEPT 2>/dev/null || true; "
                f"sudo ufw --force enable"
            )
            msg = "⚡ Uzaq serverdə standart icazəli portlar açılır (22, Panel, Portainer, Postgres)..."

        self.log_remote(f"\n--- {msg} ---")

        def task():
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=5", "-i", key_path, f"{user}@{ip}", cmd]
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
            proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding='utf-8', errors='replace', creationflags=creationflags)
            if proc.returncode == 0:
                self.log_remote("✅ Firewall statusu uğurla yeniləndi!")
                self.gui.root.after(500, self.check_remote_fw_status)
            else:
                self.log_remote(f"❌ Firewall xətası: {proc.stderr}")
        
        threading.Thread(target=task, daemon=True).start()

    def check_remote_port_status(self, show_warning=True):
        port = self.gui.target_port_entry.get().strip()
        if not port.isdigit():
            if show_warning:
                messagebox.showwarning("Xəta", "Zəhmət olmasa düzgün port daxil edin!")
            return
            
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        
        self.gui.lbl_port_status.config(text="Yoxlanılır... ⏳", fg="#FFF")
        
        def task():
            cmd = f"sudo LC_ALL=C ufw status | grep -q 'Status: active' && sudo LC_ALL=C ufw status | grep -w '{port}/tcp' && echo 'OPEN' || echo 'CLOSED'"
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=5", "-i", key_path, f"{user}@{ip}", cmd]
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
            proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding='utf-8', errors='replace', creationflags=creationflags)
            
            res = proc.stdout.strip() if proc.returncode == 0 else "CLOSED"
            if "OPEN" in res:
                self.gui.root.after(0, lambda: self.gui.lbl_port_status.config(text="Açıq 🟢", fg="#2ECC71"))
                self.gui.root.after(0, lambda: self.gui.btn_port_toggle.config(text="🔒 Portu Bağla", bg="#C0392B"))
            else:
                self.gui.root.after(0, lambda: self.gui.lbl_port_status.config(text="Bağlı 🔴", fg="#E74C3C"))
                self.gui.root.after(0, lambda: self.gui.btn_port_toggle.config(text="🔓 Portu Aç", bg="#27AE60"))
        
        threading.Thread(target=task, daemon=True).start()

    def toggle_remote_port(self):
        port = self.gui.target_port_entry.get().strip()
        if not port.isdigit(): return
        
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        
        current_status = self.gui.lbl_port_status.cget("text")
        
        if "Açıq" in current_status:
            action_cmd = (
                f"sudo ufw delete allow {port}/tcp 2>/dev/null || true; "
                f"sudo iptables -D INPUT -p tcp --dport {port} -j ACCEPT 2>/dev/null || true; "
                f"while sudo iptables -D DOCKER-USER -p tcp --dport {port} -j ACCEPT 2>/dev/null; do :; done; "
                f"sudo iptables -A DOCKER-USER -p tcp --dport {port} -j DROP 2>/dev/null || true; "
                f"sudo ufw reload 2>/dev/null || true"
            )
            msg_success = f"✅ Port {port} uğurla bağlandı!"
        else:
            action_cmd = (
                f"sudo ufw allow {port}/tcp 2>/dev/null || true; "
                f"sudo iptables -I INPUT -p tcp --dport {port} -j ACCEPT 2>/dev/null || true; "
                f"while sudo iptables -D DOCKER-USER -p tcp --dport {port} -j DROP 2>/dev/null; do :; done; "
                f"while sudo iptables -D DOCKER-USER -p tcp --dport {port} -j ACCEPT 2>/dev/null; do :; done; "
                f"sudo iptables -I DOCKER-USER 1 -p tcp --dport {port} -j ACCEPT 2>/dev/null || true; "
                f"sudo ufw reload 2>/dev/null || true"
            )
            msg_success = f"✅ Port {port} uğurla açıldı (UFW + Docker iptables daxil)!"
            
        self.log_remote(f"\n--- Port {port} üzərində əməliyyat aparılır... ---")
        
        def task():
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=5", "-i", key_path, f"{user}@{ip}", action_cmd]
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
            proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding='utf-8', errors='replace', creationflags=creationflags)
            if proc.returncode == 0:
                self.log_remote(msg_success)
                self.gui.root.after(0, self.check_remote_port_status)
            else:
                self.log_remote(f"❌ Xəta baş verdi: {proc.stderr}")
        
        threading.Thread(target=task, daemon=True).start()

    def remote_list_ports(self):
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        if not ip or not user or not key_path: return

        self.log_remote("\n--- Uzaq Server Açıq / İcazəli Portları ---")
        
        cmd = """
        echo '=== AÇIQ TCP PORTLARI ==='
        sudo ss -tlnp | awk 'NR>1 {
            split($4, a, ":"); 
            port=a[length(a)]; 
            split($6, b, "\\""); 
            proc=b[2];
            if(proc=="") proc="Bilinməyən";
            print "-> Port: " port " [" proc "]"
        }' | sort -V
        
        echo ''
        echo '=== UFW İCAZƏLİ PORTLAR ==='
        sudo ufw status numbered
        """
        
        def task():
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=5", "-i", key_path, f"{user}@{ip}", cmd]
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
            proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding='utf-8', errors='replace', creationflags=creationflags)
            self.log_remote(proc.stdout)
            
        threading.Thread(target=task, daemon=True).start()

    def refresh_remote_logs(self):
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        if not ip or not user or not key_path: return
        
        self.log_remote("\n--- Son 15 deployment logu yenilənir... ---")
        def task():
            cmd = "sudo docker logs --tail 15 masterdeploy 2>/dev/null || echo 'masterdeploy adında docker konteyneri tapılmadı!'"
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=5", "-i", key_path, f"{user}@{ip}", cmd]
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
            proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding='utf-8', errors='replace', creationflags=creationflags)
            if proc.returncode == 0:
                self.log_remote(proc.stdout)
            else:
                self.log_remote("❌ Loglar yenilənə bilmədi: Serverə qoşulmaq olmur.")
        threading.Thread(target=task, daemon=True).start()

    def update_masterdeploy(self):
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        panel_port = self.gui.panel_port_entry.get().strip() or "3000"
        if not ip or not user or not key_path:
            messagebox.showwarning("Xəta", "Əvvəlcə serverə qoşulun!")
            return

        if not messagebox.askyesno("Təsdiq", f"MasterDeploy ən son versiyaya yenilənsin?\n({ip})"):
            return

        self.log_remote(f"\n--- MasterDeploy YENİLƏNİR ({ip}) ---")

        from tkinter import simpledialog
        token = simpledialog.askstring("GitHub Token", "GitHub Personal Access Token (PAT) daxil edin:", show="*")
        if not token:
            self.log_remote("❌ Yeniləmə ləğv edildi: GitHub Token daxil edilmədi.")
            return
        try:
            cmd = remote_panel_script(panel_port, token)
        except (OSError, ValueError) as exc:
            self.log_remote(f"Quraşdırma paketi hazırlanmadı: {exc}")
            return

        def task():
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=accept-new", "-o", "ConnectTimeout=30",
                       "-i", key_path, f"{user}@{ip}", "bash -s"]
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
            proc = subprocess.run(ssh_cmd, input=cmd.encode("utf8"), stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT, creationflags=creationflags)
            self.log_remote(proc.stdout.decode("utf8", errors="replace"))
            if proc.returncode == 0:
                self.log_remote("🎉 MasterDeploy uğurla yeniləndi!")
            else:
                self.log_remote("❌ Yeniləmə xətası baş verdi!")

        threading.Thread(target=task, daemon=True).start()

    def remote_reboot(self):
        if not messagebox.askyesno("Təsdiq", "Serveri yenidən başlatmaq istədiyinizə əminsiniz?"): return
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        self.log_remote(f"\n--- SERVER RESTART EDİLİR ({ip}) ---")
        def task():
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=5", "-i", key_path, f"{user}@{ip}", "sudo reboot"]
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
            subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=creationflags)
        threading.Thread(target=task, daemon=True).start()
        self.log_remote("Serverə restart əmri verildi! 1-2 dəqiqə əlaqə kəsiləcək.")

    def stop_all_services(self):
        if not messagebox.askyesno("Təsdiq", "Uzaq serverdəki BÜTÜN aktiv Docker konteynerlərini dayandırmaq istədiyinizə əminsiniz?"):
            return
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        if not ip or not user or not key_path: return

        self.log_remote(f"\n--- BÜTÜN DOCKER KONTEYNERLƏRİ DAYANDIRILIR ({ip}) ---")

        cmd = "sudo docker stop $(sudo docker ps -q) 2>/dev/null || echo 'Aktiv konteyner tapılmadı!'"

        def task():
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=10", "-i", key_path, f"{user}@{ip}", cmd]
            creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
            proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding='utf-8', errors='replace', creationflags=creationflags)
            self.log_remote(proc.stdout)
            self.log_remote("✅ Bütün aktiv konteynerlər dayandırıldı!")

        threading.Thread(target=task, daemon=True).start()

    # ==========================================
    # LOCAL TAB (LOCAL PC BACKEND)
    # ==========================================
    def test_local_connection(self):
        if os.name == 'nt':
            self.log_local("\n--- Windows Administrator İcazəsi Yoxlanılır ---")
            self.gui.btn_local_check.config(state=tk.DISABLED, text="Gözləyin...")
            
            def task():
                try:
                    import ctypes
                    is_admin = ctypes.windll.shell32.IsUserAnAdmin() != 0
                    
                    if is_admin:
                        self.log_local("✅ ADMİNİSTRATOR İCAZƏSİ TƏSDİQLƏNDİ!")
                        self.gui.root.after(0, lambda: self.gui.toggle_local_buttons(tk.NORMAL))
                        self.gui.root.after(0, lambda: messagebox.showinfo("Uğurlu", "Administrator icazəsi təsdiqləndi!"))
                    else:
                        self.log_local("⚠️ Administrator icazəsi yoxdur. İcazə tələbi göndərilir...")
                        import sys
                        script_path = os.path.abspath(sys.argv[0])
                        params = " ".join([f'"{arg}"' for arg in sys.argv[1:]])
                        
                        self.log_local("🔄 Administrator pəncərəsi açılır, lütfən təsdiqləyin...")
                        ret = ctypes.windll.shell32.ShellExecuteW(None, "runas", sys.executable, f'"{script_path}" {params}', None, 1)
                        
                        if int(ret) > 32:
                            self.log_local("✅ Yeni administrator pəncərəsi açıldı. Bu pəncərəni bağlaya bilərsiniz.")
                            self.gui.root.after(500, self.gui.root.destroy)
                        else:
                            self.log_local("❌ UAC təsdiq edilmədi və ya imtina olundu!")
                            self.gui.root.after(0, lambda: messagebox.showerror("Xəta", "Quraşdırmanı davam etmək üçün Administrator icazəsi verməlisiniz!"))
                except Exception as e:
                    self.log_local(f"❌ SİSTEM XƏTASI: {e}")
                self.gui.root.after(0, lambda: self.gui.btn_local_check.config(state=tk.NORMAL, text="🔐 İcazəni Yoxla", bg=BTN_CHECK))
            
            threading.Thread(target=task, daemon=True).start()
            return
            
        sudo_pass = self.gui.local_pass_entry.get().strip()
        if not sudo_pass:
            messagebox.showwarning("Xəta", "Sudo (Administrator) parolunu daxil edin!")
            return

        self.log_local("\n--- Yerli Sudo İcazəsi Yoxlanılır ---")
        self.gui.btn_local_check.config(state=tk.DISABLED, text="Gözləyin...")
        
        def task():
            cmd = ["sudo", "-S", "echo", "Sudo isleyen veziyyetdedir"]
            try:
                proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                out, err = proc.communicate(input=sudo_pass + "\n")
                if proc.returncode == 0:
                    self.log_local("✅ SUDO İCAZƏSİ TƏSDİQLƏNDİ!")
                    self.gui.root.after(0, lambda: self.gui.toggle_local_buttons(tk.NORMAL))
                    if "Uğurlu" not in str(messagebox):
                        self.gui.root.after(0, lambda: messagebox.showinfo("Uğurlu", "Administrator icazəsi qəbul edildi!"))
                    self.gui.root.after(100, self.check_local_fw_status)
                    self.gui.root.after(150, lambda: self.check_local_port_status(show_warning=False))
                else:
                    self.log_local(f"❌ XƏTA (Böyük ehtimal parol səhvdir):\n{err}")
            except Exception as e:
                self.log_local(f"❌ SİSTEM XƏTASI: {e}")
            self.gui.root.after(0, lambda: self.gui.btn_local_check.config(state=tk.NORMAL, text="🔐 İcazəni Yoxla", bg=BTN_CHECK))

        threading.Thread(target=task, daemon=True).start()

    def check_local_fw_status(self):
        sudo_pass = self.gui.local_pass_entry.get().strip()
        if not sudo_pass: return

        self.gui.lbl_local_fw_status.config(text="Firewall: Yoxlanılır... ⏳", fg="#FFF")

        def task():
            cmd = "sudo -S LC_ALL=C ufw status"
            try:
                proc = subprocess.Popen(["bash", "-c", cmd], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                out, err = proc.communicate(input=sudo_pass + "\n")
                
                self.log_local("\n[DIAGNOSTICS] Lokal UFW statusu yoxlanılır...")
                
                has_allowed_ports = False
                for line in out.splitlines():
                    if "ALLOW" in line and "22/tcp" not in line:
                        has_allowed_ports = True
                        break
                
                if "Status: active" in out and has_allowed_ports:
                    self.log_local("[DIAGNOSTICS] Firewall statusu: AKTİV (Portlar açıq)")
                    self.gui.root.after(0, lambda: self.gui.lbl_local_fw_status.config(text="Firewall: Portlar Açıq 🟢", fg="#2ECC71"))
                    self.gui.root.after(0, lambda: self.gui.btn_local_fw_toggle.config(text="🔒 Bütün Portları Bağla", bg="#C0392B"))
                else:
                    self.log_local("[DIAGNOSTICS] Firewall statusu: DEAKTİV (Bütün Portlar Bağlı)")
                    self.gui.root.after(0, lambda: self.gui.lbl_local_fw_status.config(text="Firewall: Portlar Bağlı 🔴", fg="#E74C3C"))
                    self.gui.root.after(0, lambda: self.gui.btn_local_fw_toggle.config(text="🔓 Portları Aç", bg="#27AE60"))
            except Exception as e:
                self.log_local(f"[DIAGNOSTICS] Sistem xətası: {e}")
        
        threading.Thread(target=task, daemon=True).start()

    def toggle_local_fw(self):
        sudo_pass = self.gui.local_pass_entry.get().strip()
        if not sudo_pass:
            messagebox.showwarning("Xəta", "Sudo parolunu daxil edin!")
            return

        current_fw = self.gui.lbl_local_fw_status.cget("text")
        panel_port = self.gui.local_panel_port_entry.get().strip() or "3000"
        portainer_port = self.gui.local_portainer_port_entry.get().strip() or "9000"
        
        if "Portlar Açıq" in current_fw:
            bash_cmds = (
                "ufw --force reset; "
                "ufw default deny incoming; "
                "ufw default allow outgoing; "
                "ufw allow 22/tcp; "
                "ufw --force enable; "
                f"iptables -I DOCKER-USER -p tcp --dport {panel_port} -j DROP 2>/dev/null || true; "
                f"iptables -I DOCKER-USER -p tcp --dport {portainer_port} -j DROP 2>/dev/null || true; "
                f"iptables -I INPUT -p tcp --dport {panel_port} -j DROP 2>/dev/null || true; "
                f"iptables -I INPUT -p tcp --dport {portainer_port} -j DROP 2>/dev/null || true; "
                f"iptables -I OUTPUT -p tcp --dport {panel_port} -j DROP 2>/dev/null || true; "
                f"iptables -I OUTPUT -p tcp --dport {portainer_port} -j DROP 2>/dev/null || true"
            )
            cmd = f"sudo -S bash -c '{bash_cmds}'"
            msg = f"🔒 Lokal firewall: bütün portlar bağlanır (yalnız SSH 22 açıq qalır, {panel_port} və {portainer_port} bloklanır)..."
        else:
            bash_cmds = (
                f"ufw allow 22/tcp 2>/dev/null || true; "
                f"ufw allow {panel_port}/tcp 2>/dev/null || true; "
                f"ufw allow {portainer_port}/tcp 2>/dev/null || true; "
                f"ufw --force enable; "
                f"iptables -D DOCKER-USER -p tcp --dport {panel_port} -j DROP 2>/dev/null || true; "
                f"iptables -D DOCKER-USER -p tcp --dport {portainer_port} -j DROP 2>/dev/null || true; "
                f"iptables -D INPUT -p tcp --dport {panel_port} -j DROP 2>/dev/null || true; "
                f"iptables -D INPUT -p tcp --dport {portainer_port} -j DROP 2>/dev/null || true; "
                f"iptables -D OUTPUT -p tcp --dport {panel_port} -j DROP 2>/dev/null || true; "
                f"iptables -D OUTPUT -p tcp --dport {portainer_port} -j DROP 2>/dev/null || true"
            )
            cmd = f"sudo -S bash -c '{bash_cmds}'"
            msg = f"🔓 Lokal firewall: portlar açılır (22, {panel_port}, {portainer_port})..."

        self.log_local(f"\n--- {msg} ---")

        def task():
            try:
                proc = subprocess.Popen(
                    ["bash", "-c", cmd],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True
                )
                out, err = proc.communicate(input=sudo_pass + "\n")
                err_clean = "\n".join(
                    l for l in err.splitlines()
                    if "[sudo]" not in l and "password" not in l.lower()
                )
                if proc.returncode == 0:
                    self.log_local("✅ Lokal firewall statusu uğurla yeniləndi!")
                else:
                    self.log_local(f"⚠️ Xəbərdarlıq: {err_clean.strip() or out.strip()}")
                self.gui.root.after(500, self.check_local_fw_status)
            except Exception as e:
                self.log_local(f"❌ Xəta: {e}")

        threading.Thread(target=task, daemon=True).start()

    def check_local_port_status(self, show_warning=True):
        port = self.gui.local_target_port_entry.get().strip()
        if not port.isdigit():
            if show_warning:
                messagebox.showwarning("Xəta", "Zəhmət olmasa daxil edin!")
            return
            
        sudo_pass = self.gui.local_pass_entry.get().strip()
        self.gui.lbl_local_port_status.config(text="Yoxlanılır... ⏳", fg="#FFF")
        
        def task():
            cmd = (
                f"sudo -S LC_ALL=C ufw status | grep -w '{port}/tcp' && "
                f"(sudo -S iptables -L DOCKER-USER -n 2>/dev/null | grep -q 'DROP.*dpt:{port}' || "
                f"sudo -S iptables -L OUTPUT -n 2>/dev/null | grep -q 'DROP.*dpt:{port}') && "
                f"echo 'BLOCKED' || echo 'OPEN_OR_DENY'"
            )
            try:
                proc = subprocess.Popen(["bash", "-c", cmd], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                out, _ = proc.communicate(input=sudo_pass + "\n" + sudo_pass + "\n" + sudo_pass + "\n")
                
                if "ALLOW" in out and "BLOCKED" not in out:
                    self.gui.root.after(0, lambda: self.gui.lbl_local_port_status.config(text="Açıq 🟢", fg="#2ECC71"))
                    self.gui.root.after(0, lambda: self.gui.btn_local_port_toggle.config(text="🔒 Portu Bağla", bg="#C0392B"))
                else:
                    self.gui.root.after(0, lambda: self.gui.lbl_local_port_status.config(text="Bağlı 🔴", fg="#E74C3C"))
                    self.gui.root.after(0, lambda: self.gui.btn_local_port_toggle.config(text="🔓 Portu Aç", bg="#27AE60"))
            except Exception as e:
                self.gui.root.after(0, lambda: self.gui.lbl_local_port_status.config(text="Xəta ⚠️", fg="#FFF"))
        
        threading.Thread(target=task, daemon=True).start()

    def toggle_local_port(self):
        port = self.gui.local_target_port_entry.get().strip()
        if not port.isdigit(): return
        
        sudo_pass = self.gui.local_pass_entry.get().strip()
        current_status = self.gui.lbl_local_port_status.cget("text")
        
        if "Açıq" in current_status:
            bash_cmds = (
                f"ufw delete allow {port}/tcp 2>/dev/null || true; "
                f"iptables -D INPUT -p tcp --dport {port} -j ACCEPT 2>/dev/null || true; "
                f"iptables -I DOCKER-USER -p tcp --dport {port} -j DROP 2>/dev/null || true; "
                f"iptables -I INPUT -p tcp --dport {port} -j DROP 2>/dev/null || true; "
                f"iptables -I OUTPUT -p tcp --dport {port} -j DROP 2>/dev/null || true"
            )
            cmd = f"sudo -S bash -c '{bash_cmds}'"
            msg_success = f"✅ Lokal Port {port} uğurla bağlandı (Docker daxil)!"
        else:
            bash_cmds = (
                f"ufw allow {port}/tcp 2>/dev/null || true; "
                f"iptables -I INPUT -p tcp --dport {port} -j ACCEPT 2>/dev/null || true; "
                f"iptables -D DOCKER-USER -p tcp --dport {port} -j DROP 2>/dev/null || true; "
                f"iptables -D INPUT -p tcp --dport {port} -j DROP 2>/dev/null || true; "
                f"iptables -D OUTPUT -p tcp --dport {port} -j DROP 2>/dev/null || true"
            )
            cmd = f"sudo -S bash -c '{bash_cmds}'"
            msg_success = f"✅ Lokal Port {port} uğurla açıldı!"
            
        self.log_local(f"\n--- Lokal Port {port} üzərində əməliyyat aparılır... ---")
        
        def task():
            try:
                proc = subprocess.Popen(["bash", "-c", cmd], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                _, _ = proc.communicate(input=sudo_pass + "\n")
                self.log_local(msg_success)
                self.gui.root.after(0, self.check_local_port_status)
            except Exception as e:
                self.log_local(f"❌ Xəta: {e}")
        
        threading.Thread(target=task, daemon=True).start()

    def local_list_ports(self):
        sudo_pass = self.gui.local_pass_entry.get().strip()
        if not sudo_pass:
            messagebox.showwarning("Xəta", "Sudo parolunu daxil edin!")
            return
            
        self.log_local("\n--- Lokal PC Açıq / İcazəli Portları ---")
        cmd = """
        echo '=== AÇIQ TCP PORTLARI ==='
        sudo -S ss -tlnp | awk 'NR>1 {
            split($4, a, ":"); 
            port=a[length(a)]; 
            split($6, b, "\\""); 
            proc=b[2];
            if(proc=="") proc="Bilinməyən";
            print "-> Port: " port " [" proc "]"
        }' | sort -V
        
        echo ''
        echo '=== UFW İCAZƏLİ PORTLAR ==='
        sudo -S ufw status numbered
        """
        def task():
            try:
                proc = subprocess.Popen(["bash", "-c", cmd], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
                out, _ = proc.communicate(input=sudo_pass + "\n")
                clean_out = "\n".join([line for line in out.splitlines() if "[sudo] password" not in line])
                self.log_local(clean_out)
            except Exception as e:
                self.log_local(f"❌ Xəta: {e}")
        threading.Thread(target=task, daemon=True).start()

    def enable_docker_wsl_integration(self):
        if os.name != 'nt': return
        try:
            appdata = os.environ.get("APPDATA", "")
            docker_dir = os.path.join(appdata, "Docker")
            os.makedirs(docker_dir, exist_ok=True)
            
            # Docker CLI inteqrasiyasını yoxlayırıq (hər hansı warning vermədən 0 qaytarmalıdır)
            integration_active = False
            try:
                check_cli = subprocess.run(["wsl", "-d", "Ubuntu", "docker", "--version"], capture_output=True, text=True, creationflags=subprocess.CREATE_NO_WINDOW)
                if check_cli.returncode == 0:
                    integration_active = True
            except:
                pass

            # Docker Engine (daemon) arxa planda işləyirmi?
            daemon_running = False
            if integration_active:
                try:
                    check_daemon = subprocess.run(["wsl", "-d", "Ubuntu", "docker", "ps"], capture_output=True, text=True, creationflags=subprocess.CREATE_NO_WINDOW)
                    if check_daemon.returncode == 0:
                        daemon_running = True
                except:
                    pass

            updated = False
            
            # 1. settings.json yenilənir
            settings_path = os.path.join(docker_dir, "settings.json")
            settings = {}
            if os.path.exists(settings_path):
                try:
                    with open(settings_path, "r") as f:
                        settings = json.load(f)
                except:
                    pass
            
            settings["wslEngineEnabled"] = True
            active_distros = settings.get("activeWslDistros", [])
            if "Ubuntu" not in active_distros:
                active_distros.append("Ubuntu")
                settings["activeWslDistros"] = active_distros
                updated = True
                
            with open(settings_path, "w") as f:
                json.dump(settings, f, indent=2)
                
            # 2. settings-store.json yenilənir
            store_path = os.path.join(docker_dir, "settings-store.json")
            store_settings = {}
            if os.path.exists(store_path):
                try:
                    with open(store_path, "r") as f:
                        store_settings = json.load(f)
                except:
                    pass
            
            store_settings["wslEngineEnabled"] = True
            store_distros = store_settings.get("activeWslDistros", [])
            if "Ubuntu" not in store_distros:
                store_distros.append("Ubuntu")
                store_settings["activeWslDistros"] = store_distros
                updated = True
                
            with open(store_path, "w") as f:
                json.dump(store_settings, f, indent=2)
            
            # İnteqrasiya aktiv deyilsə, yenidən başladılma mütləqdir
            if not integration_active:
                updated = True
            
            if updated:
                self.log_local("✅ Docker WSL İnteqrasiya faylları yeniləndi/yoxlanıldı.")
                self.log_local("🔄 Ayarların aktiv edilməsi üçün Docker Desktop backend prosesləri dayandırılır...")
                subprocess.run(["taskkill", "/F", "/IM", "Docker Desktop.exe"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
                subprocess.run(["taskkill", "/F", "/IM", "com.docker.backend.exe"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
                time.sleep(3)
            
            # Start/Ensure Docker is running
            try:
                task_check = subprocess.run(["tasklist", "/FI", "IMAGENAME eq Docker Desktop.exe"], capture_output=True, text=True, creationflags=subprocess.CREATE_NO_WINDOW)
                if "Docker Desktop.exe" not in task_check.stdout or updated:
                    self.log_local("🔄 Docker Desktop başladılır...")
                    possible_paths = [
                        "C:\\Program Files\\Docker\\Docker\\Docker Desktop.exe",
                        "E:\\Docker\\Docker\\Docker Desktop.exe",
                        "E:\\Docker\\Docker Desktop.exe"
                    ]
                    started = False
                    for path in possible_paths:
                        if os.path.exists(path):
                            subprocess.Popen([path])
                            started = True
                            break
                    if started:
                        self.log_local("✅ Docker Desktop başladıldı (İnteqrasiyanın və xidmətlərin açılması üçün 15 saniyə gözlənilir)...")
                        time.sleep(15)
                    else:
                        self.log_local("⚠️ Docker Desktop.exe tapılmadı. Lütfən Docker Desktop-u əllə başladın.")
                else:
                    if not daemon_running:
                        self.log_local("⚠️ Docker Desktop açıqdır, lakin Docker Engine (daemon) hələ tam hazır deyil. Zəhmət olmasa Docker-in tam açılmasını gözləyin.")
                    else:
                        self.log_local("✅ Docker Desktop və WSL İnteqrasiyası tam aktiv və işlək vəziyyətdədir.")
            except Exception as e:
                self.log_local(f"⚠️ Docker-i başladarkən xəbərdarlıq: {e}")
                
        except Exception as e:
            self.log_local(f"⚠️ Docker WSL inteqrasiyası zamanı xəta: {e}")

    def run_local_task(self, cmd_func, confirm=None):
        if os.name == 'nt':
            # Windows-da bəzi əmrlər (məsələn Docker və ya WSL qurmaq) birbaşa Windows API/PowerShell istifadə edir
            # Buna görə onlara ayrıca metodlar yazırıq (install_local_docker və install_local_wsl)
            # Standart swap və panel qurma kimi Linux əmrlərini isə WSL üzərindən icra edirik
            pass
            
        if confirm and not messagebox.askyesno("Təsdiq", confirm):
            return
            
        sudo_pass = self.gui.local_pass_entry.get().strip()
        swap_gb = self.gui.local_swap_entry.get().strip()
        if not swap_gb.isdigit(): swap_gb = "2"
        panel_port = self.gui.local_panel_port_entry.get().strip() or "3000"
        portainer_port = self.gui.local_portainer_port_entry.get().strip() or "9000"
        
        self.save_config()
        self.enable_docker_wsl_integration()
        cmd = cmd_func(swap_gb, panel_port, portainer_port)
        
        self.log_local("\n--- Yerli Quraşdırma Başladı ---")
        self.gui.toggle_local_buttons(tk.DISABLED)
        
        def task():
            try:
                if os.name == 'nt':
                    self.log_local("Windows-da WSL (Ubuntu) üzərindən işə salınır...")
                    # Sudo docker əmrlərini normal docker ilə əvəzləyirik (çünki root PATH-ində Windows qovluqları olmur)
                    wsl_cmd_str = cmd.replace("sudo docker ", "docker ")
                    # İnteqrasiya helper xətasını aradan qaldırmaq üçün konfiqurasiya faylını sıfırlayırıq
                    wsl_cmd_str = "mkdir -p ~/.docker && echo '{}' > ~/.docker/config.json && " + wsl_cmd_str
                    wsl_cmd = ["wsl", "-d", "Ubuntu", "bash", "-c", wsl_cmd_str]
                    creationflags = subprocess.CREATE_NO_WINDOW
                    proc = subprocess.Popen(wsl_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1, universal_newlines=True, creationflags=creationflags)
                else:
                    proc = subprocess.Popen(["bash", "-c", cmd], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1, universal_newlines=True)
                    # Sudo parolunu avtomatik ötürürük
                    proc.stdin.write(sudo_pass + "\n")
                    proc.stdin.flush()
                
                while True:
                    line = proc.stdout.readline()
                    if not line: break
                    clean_line = line.strip()
                    if "[sudo] password" not in clean_line:
                        self.log_local(line.rstrip())
                        
                proc.stdout.close()
                proc.wait()
                if proc.returncode == 0:
                    self.log_local("✅ YERLİ ƏMƏLİYYAT UĞURLA BİTDİ!")
                else:
                    self.log_local(f"❌ Əməliyyat xəta ilə bitdi: {proc.returncode}")
            except Exception as e:
                self.log_local(f"❌ Sistem xətası: {e}")
            self.gui.root.after(0, lambda: self.gui.toggle_local_buttons(tk.NORMAL))
            self.gui.root.after(200, self.check_local_fw_status)
            
        threading.Thread(target=task, daemon=True).start()

    # ==========================================
    # COMMAND GENERATORS
    # ==========================================
    def get_cmd_swap(self, swap_gb, panel_p, port_p):
        swap_mb = int(swap_gb) * 1024
        cmd = """
echo 'Swap Sazlanır...';
if grep -q '/swapfile' /proc/swaps; then
    echo 'Mövcud Swap söndürülür...';
    sudo swapoff /swapfile;
    sudo rm -f /swapfile;
fi;
sudo fallocate -l SWAP_GBG /swapfile || sudo dd if=/dev/zero of=/swapfile bs=1M count=SWAP_MB;
sudo chmod 600 /swapfile;
sudo mkswap /swapfile;
sudo swapon /swapfile;
grep -q '/swapfile' /etc/fstab || echo '/swapfile none swap sw 0 0' | sudo tee -a /etc/fstab;
sudo sysctl vm.swappiness=10;
echo '✅ Swap uğurla quruldu!';
"""
        return cmd.replace("SWAP_GB", str(swap_gb)).replace("SWAP_MB", str(swap_mb))

    def get_cmd_git(self, swap_gb, panel_p, port_p):
        return """
echo 'Git yoxlanılır...';
if ! command -v git > /dev/null 2>&1; then
    sudo apt-get update && sudo apt-get install -y git;
    echo '✅ Git quraşdırıldı!';
else
    echo '✅ Git artıq mövcuddur: '$(git --version);
fi;
"""

    def get_cmd_docker(self, swap_gb, panel_p, port_p):
        pkgs = []
        if self.gui.docker_engine_var.get(): pkgs.append("docker-ce")
        if self.gui.docker_cli_var.get(): pkgs.append("docker-ce-cli")
        if self.gui.docker_containerd_var.get(): pkgs.append("containerd.io")
        if self.gui.docker_buildx_var.get(): pkgs.append("docker-buildx-plugin")
        if self.gui.docker_compose_var.get(): pkgs.append("docker-compose-plugin")
        
        pkg_str = " ".join(pkgs)
        
        return f"""
echo 'Docker yoxlanılır...';
sudo apt-get update;
sudo apt-get install -y ca-certificates curl gnupg lsb-release;
sudo mkdir -p /etc/apt/keyrings;
curl -fsSL https://download.docker.com/linux/ubuntu/gpg | sudo gpg --dearmor -y -o /etc/apt/keyrings/docker.gpg 2>/dev/null || true;
echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.gpg] https://download.docker.com/linux/ubuntu $(lsb_release -cs) stable" | sudo tee /etc/apt/sources.list.d/docker.list > /dev/null;
sudo apt-get update;
sudo apt-get install -y {pkg_str};
sudo systemctl enable docker; sudo systemctl start docker;
echo '✅ Docker komponentləri uğurla quraşdırıldı!';
"""

    def get_cmd_panel(self, swap_gb, panel_p, port_p):
        token = ""
        if hasattr(self.gui, 'token_var'):
            token = self.gui.token_var.get().strip()
            
        if not token:
            self.log_local("❌ XƏTA: GitHub Token daxil edilməyib! Zəhmət olmasa sol paneldə GitHub Tokeninizi qeyd edin.")
            token = "dummy_token"
        return f"""
echo 'MasterDeploy Qurulur (GHCR hazır imic)...';
sudo ufw default deny incoming 2>/dev/null || true;
sudo ufw default allow outgoing 2>/dev/null || true;
sudo ufw allow 22/tcp 2>/dev/null || true;
sudo ufw allow {panel_p}/tcp 2>/dev/null || true;
sudo ufw allow 5432/tcp 2>/dev/null || true;
sudo iptables -I DOCKER-USER 1 -p tcp --dport 5432 -j ACCEPT 2>/dev/null || true;
sudo ufw --force enable 2>/dev/null || true;
sudo docker network inspect md-vpn >/dev/null 2>&1 || sudo docker network create md-vpn;
sudo mkdir -p /data/mdupdate/control /data/mdupdate/gateway-assets /data/mdpublic/report /data/mdwg/control /data/mdhttps/public-routes /data/mdhttps/tunnels /data/md-links;
sudo chmod 711 /data/mdupdate/control;
if [ ! -f /etc/mdupdate.env ]; then
    MD_SEC=$(python3 -c 'import secrets; print(secrets.token_hex(32))');
    printf 'MD_UPDATE_SECRET=%s\n' "$MD_SEC" | sudo tee /etc/mdupdate.env >/dev/null;
    sudo chmod 600 /etc/mdupdate.env;
fi;
sudo docker stop masterdeploy 2>/dev/null || true;
sudo docker rm masterdeploy 2>/dev/null || true;
echo 'GHCR login olunur...';
echo '{token}' | sudo docker login ghcr.io -u oauth2 --password-stdin;
echo 'GHCR-dan imic çəkilir...';
sudo docker pull ghcr.io/kral14/server-repo-rust:latest;
sudo docker run -d --name masterdeploy --restart always --network md-vpn \\
    -p {panel_p}:3000 \\
    --env-file /etc/mdupdate.env \\
    -e MASTERDEPLOY_TRUST_PROXY=1 \\
    -v /data/masterdeploy:/app/data \\
    -v /data/mdupdate/control:/run/mdupdate \\
    -v /data/mdpublic/report:/run/mdpublic:ro \\
    -v /data/mdwg/control:/run/mdwg:ro \\
    -e PORT=3000 \\
    ghcr.io/kral14/server-repo-rust:latest;
echo '✅ MasterDeploy Paneli Quraşdırıldı (docker.sock olmadan)! Port: {panel_p}';
"""

    def get_cmd_all(self, swap_gb, panel_p, port_p):
        swap_cmd = self.get_cmd_swap(swap_gb, panel_p, port_p)
        git_cmd = self.get_cmd_git(swap_gb, panel_p, port_p)
        docker_cmd = self.get_cmd_docker(swap_gb, panel_p, port_p)
        panel_cmd = self.get_cmd_panel(swap_gb, panel_p, port_p)
        
        return f"{swap_cmd}\n{git_cmd}\n{docker_cmd}\n{panel_cmd}"

    def get_cmd_clean(self, swap_gb, panel_p, port_p):
        return """
echo 'MasterDeploy Paneli və Docker konteynerləri sıfırlanır...';
sudo docker stop $(sudo docker ps -aq) 2>/dev/null || true;
sudo docker rm $(sudo docker ps -aq) 2>/dev/null || true;
sudo docker rmi $(sudo docker images -q) 2>/dev/null || true;
sudo rm -rf /data/masterdeploy;
sudo ufw reset --force;
echo '✅ Bütün təmizlik işləri uğurla bitdi!';
"""

    def run_remote_clean_task(self):
        confirm = messagebox.askyesno("Təsdiq", "Seçilmiş komponentləri uzaq serverdən silmək istədiyinizə əminsiniz?")
        if not confirm: return
        
        commands = []
        commands.append("echo 'Uzaq Server Təmizlənməsi Başladı...';")
        
        if self.gui.clean_masterdeploy_var.get():
            commands.append("echo 'Yalnız MasterDeploy konteyneri dayandırılır və silinir...';")
            commands.append("sudo docker stop masterdeploy 2>/dev/null || true;")
            commands.append("sudo docker rm masterdeploy 2>/dev/null || true;")
            
        if self.gui.clean_all_docker_var.get():
            commands.append("echo 'Bütün Docker konteynerləri və imicləri silinir...';")
            commands.append("sudo docker stop $(sudo docker ps -aq) 2>/dev/null || true;")
            commands.append("sudo docker rm $(sudo docker ps -aq) 2>/dev/null || true;")
            commands.append("sudo docker rmi $(sudo docker images -q) 2>/dev/null || true;")
            commands.append("sudo docker system prune -a --volumes -f 2>/dev/null || true;")
            
        if self.gui.clean_data_var.get():
            commands.append("echo 'MasterDeploy Data qovluğu silinir...';")
            commands.append("sudo rm -rf /data/masterdeploy;")
            
        if self.gui.clean_ufw_var.get():
            commands.append("echo 'Firewall qaydaları sıfırlanır...';")
            commands.append("sudo ufw reset --force;")
            
        commands.append("echo '✅ Seçilənlər uğurla təmizləndi!';")
        
        full_cmd = "\n".join(commands)
        self.run_remote_task(lambda sw, pa, po: full_cmd)

    def run_local_clean_task(self):
        confirm = messagebox.askyesno("Təsdiq", "Seçilmiş komponentləri yerli kompüterdən silmək istədiyinizə əminsiniz?")
        if not confirm: return
        
        if self.gui.clean_wsl_distro_var.get():
            def wsl_task():
                self.log_local("\n--- Yerli Quraşdırma Başladı ---")
                self.gui.toggle_local_buttons(tk.DISABLED)
                self.log_local("🐧 WSL Ubuntu distribütivi tamamilə silinir...")
                try:
                    subprocess.run(["wsl", "--unregister", "Ubuntu"], creationflags=subprocess.CREATE_NO_WINDOW)
                    self.log_local("✅ WSL Ubuntu uğurla silindi!")
                except Exception as e:
                    self.log_local(f"❌ Xəta: {e}")
                self.gui.root.after(0, lambda: self.gui.toggle_local_buttons(tk.NORMAL))
            threading.Thread(target=wsl_task, daemon=True).start()
            return
            
        commands = []
        commands.append("echo 'Yerli PC Təmizlənməsi Başladı...';")
        
        if self.gui.clean_masterdeploy_var.get():
            commands.append("echo 'Yalnız MasterDeploy konteyneri dayandırılır və silinir...';")
            commands.append("docker stop masterdeploy 2>/dev/null || true;")
            commands.append("docker rm masterdeploy 2>/dev/null || true;")
            
        if self.gui.clean_all_docker_var.get():
            commands.append("echo 'Bütün Docker konteynerləri və imicləri silinir...';")
            commands.append("docker stop $(docker ps -aq) 2>/dev/null || true;")
            commands.append("docker rm $(docker ps -aq) 2>/dev/null || true;")
            commands.append("docker rmi $(docker images -q) 2>/dev/null || true;")
            commands.append("docker system prune -a --volumes -f 2>/dev/null || true;")
            
        if self.gui.clean_data_var.get():
            commands.append("echo 'MasterDeploy Data qovluğu silinir...';")
            commands.append("sudo rm -rf /data/masterdeploy;")
            
        if self.gui.clean_ufw_var.get():
            commands.append("echo 'Firewall qaydaları sıfırlanır...';")
            commands.append("sudo ufw reset --force;")
            
        commands.append("echo '✅ Seçilənlər uğurla təmizləndi!';")
        
        full_cmd = "\n".join(commands)
        self.run_local_task(lambda sw, pa, po: full_cmd)


    def get_cmd_portainer(self, swap_gb, panel_p, port_p):
        return f"""
echo 'Portainer quraşdırılır...';
sudo ufw allow {port_p}/tcp 2>/dev/null || true;
sudo docker stop portainer 2>/dev/null || true;
sudo docker rm portainer 2>/dev/null || true;
sudo docker run -d -p {port_p}:9000 --name portainer --restart=always \
    -v /var/run/docker.sock:/var/run/docker.sock \
    -v portainer_data:/data \
    portainer/portainer-ce:latest --no-setup-token;
echo '✅ Portainer quruldu! Port: {port_p}';
"""

    def get_cmd_cloudflare(self, swap_gb, panel_p, port_p):
        return """
echo 'Cloudflared yoxlanılır və quraşdırılır...';
if ! command -v cloudflared > /dev/null 2>&1; then
    sudo mkdir -p --mode=0755 /usr/share/keyrings;
    curl -fsSL https://pkg.cloudflare.com/cloudflare-main.gpg | sudo tee /usr/share/keyrings/cloudflare-main.gpg >/dev/null;
    echo 'deb [signed-by=/usr/share/keyrings/cloudflare-main.gpg] https://pkg.cloudflare.com/cloudflared any main' | sudo tee /etc/apt/sources.list.d/cloudflared.list > /dev/null;
    sudo apt-get update && sudo apt-get install -y cloudflared;
    echo '✅ Cloudflared uğurla quraşdırıldı!';
else
    echo '✅ Cloudflared artıq mövcuddur: '$(cloudflared --version);
fi;
"""

    def get_cmd_nodejs(self, swap_gb, panel_p, port_p):
        return """
echo 'Node.js və npm yoxlanılır...';
if ! command -v node > /dev/null 2>&1; then
    echo 'Node.js quraşdırılır (Version 20 LTS)...';
    sudo apt-get update && sudo apt-get install -y ca-certificates curl gnupg;
    sudo mkdir -p /etc/apt/keyrings;
    curl -fsSL https://deb.nodesource.com/gpgkey/nodesource-repo.gpg.key | sudo gpg --dearmor -o /etc/apt/keyrings/nodesource.gpg || true;
    echo "deb [signed-by=/etc/apt/keyrings/nodesource.gpg] https://deb.nodesource.com/node_20.x nodistro main" | sudo tee /etc/apt/sources.list.d/nodesource.list;
    sudo apt-get update && sudo apt-get install -y nodejs;
    echo '✅ Node.js və npm uğurla quraşdırıldı!';
    echo 'Node Versiya: '$(node -v);
    echo 'NPM Versiya: '$(npm -v);
else
    echo '✅ Node.js artıq mövcuddur: '$(node -v);
    echo '✅ NPM artıq mövcuddur: '$(npm -v);
fi;
"""

    def run_remote_task(self, cmd_func, confirm=None):
        if not self.gui: return
        if confirm and not messagebox.askyesno("Təsdiq", confirm): return
        
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        swap_gb = self.gui.swap_entry.get().strip()
        if not swap_gb.isdigit(): swap_gb = "2"
        panel_port = self.gui.panel_port_entry.get().strip() or "3000"
        portainer_port = self.gui.portainer_port_entry.get().strip() or "9000"
        
        self.save_config()
        if cmd_func in (self.get_cmd_panel, self.get_cmd_all):
            try:
                token = self.gui.token_var.get().strip() if hasattr(self.gui, "token_var") else ""
                cmd = remote_panel_script(panel_port, token, swap_gb if cmd_func == self.get_cmd_all else None)
            except (OSError, ValueError) as exc:
                self.log_remote(f"Quraşdırma paketi hazırlanmadı: {exc}")
                return
        else:
            cmd = cmd_func(swap_gb, panel_port, portainer_port).replace('\r\n', '\n')
        
        self.log_remote(f"\n--- Əməliyyat Başladı: {user}@{ip} ---")
        self.gui.toggle_remote_buttons(tk.DISABLED)
        
        def task():
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=accept-new", "-o", "ConnectTimeout=30", "-i", key_path, f"{user}@{ip}", f"bash -s"]
            try:
                creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
                proc = subprocess.Popen(ssh_cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, creationflags=creationflags)
                
                # Komandaları binary olaraq ötürürük (Windows-un \r\n çevrilməsinin qarşısını almaq üçün)
                proc.stdin.write(cmd.encode('utf-8'))
                proc.stdin.close()
                
                # Canlı olaraq oxuyuruq və decode edirik
                while True:
                    line_bytes = proc.stdout.readline()
                    if not line_bytes and proc.poll() is not None:
                        break
                    if line_bytes:
                        line = line_bytes.decode('utf-8', errors='replace')
                        self.log_remote(line.rstrip('\r\n'))
                
                proc.wait()
                if proc.returncode == 0:
                    self.log_remote("✅ UZAQ SERVERDƏ ƏMƏLİYYAT UĞURLA BİTDİ!")
                else:
                    self.log_remote(f"❌ Əməliyyat xəta kodu ilə bitdi: {proc.returncode}")
            except Exception as e:
                self.log_remote(f"❌ Xəta baş verdi: {e}")
            self.gui.root.after(0, lambda: self.gui.toggle_remote_buttons(tk.NORMAL))
            self.gui.root.after(200, self.check_remote_fw_status)
            
        threading.Thread(target=task, daemon=True).start()

    def run_custom_remote_command(self, cmd):
        if not self.gui: return
        ip = self.gui.ip_entry.get().strip()
        user = self.gui.user_entry.get().strip()
        key_path = self.gui.key_entry.get().strip()
        if not ip or not user or not key_path:
            messagebox.showwarning("Xəta", "Server məlumatlarını doldurun!")
            return
            
        self.log_remote(f"\n💻 [Terminal CMD] {user}@{ip}:~$ {cmd}")
        self.gui.toggle_remote_buttons(tk.DISABLED)
        
        def task():
            ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=15", "-i", key_path, f"{user}@{ip}", cmd]
            try:
                creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
                proc = subprocess.Popen(
                    ssh_cmd,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                    encoding='utf-8',
                    errors='replace',
                    creationflags=creationflags
                )
                while True:
                    line = proc.stdout.readline()
                    if not line and proc.poll() is not None:
                        break
                    if line:
                        self.log_remote(line.rstrip('\r\n'))
                proc.wait()
            except Exception as e:
                self.log_remote(f"❌ Xəta baş verdi: {e}")
            self.gui.root.after(0, lambda: self.gui.toggle_remote_buttons(tk.NORMAL))
            
        threading.Thread(target=task, daemon=True).start()

    def run_custom_local_command(self, cmd):
        if not self.gui: return
        sudo_pass = self.gui.local_pass_entry.get().strip()
        self.log_local(f"\n💻 [Terminal Local]:~$ {cmd}")
        self.gui.toggle_local_buttons(tk.DISABLED)
        
        def task():
            try:
                if os.name == 'nt':
                    self.log_local("Windows-da WSL (Ubuntu) üzərindən icra olunur...")
                    exec_cmd = ["wsl", "-d", "Ubuntu", "bash", "-c", cmd]
                    creationflags = subprocess.CREATE_NO_WINDOW
                    proc = subprocess.Popen(
                        exec_cmd,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.STDOUT,
                        text=True,
                        encoding='utf-8',
                        errors='replace',
                        creationflags=creationflags
                    )
                else:
                    if "sudo " in cmd and sudo_pass:
                        cmd_mod = cmd.replace("sudo ", f"echo '{sudo_pass}' | sudo -S ")
                    else:
                        cmd_mod = cmd
                    proc = subprocess.Popen(
                        ["bash", "-c", cmd_mod],
                        stdout=subprocess.PIPE,
                        stderr=subprocess.STDOUT,
                        text=True,
                        encoding='utf-8',
                        errors='replace'
                    )
                while True:
                    line = proc.stdout.readline()
                    if not line and proc.poll() is not None:
                        break
                    if line:
                        self.log_local(line.rstrip('\r\n'))
                proc.wait()
            except Exception as e:
                self.log_local(f"❌ Xəta: {e}")
            self.gui.root.after(0, lambda: self.gui.toggle_local_buttons(tk.NORMAL))
            
        threading.Thread(target=task, daemon=True).start()

    def trigger_portainer_token(self, is_local=False):
        ip = "127.0.0.1" if is_local else self.gui.ip_entry.get().strip()
        port = self.gui.local_portainer_port_entry.get().strip() if is_local else self.gui.portainer_port_entry.get().strip()
        
        if not port:
            messagebox.showwarning("Xəta", "Portainer portunu daxil edin!")
            return
            
        log_func = self.log_local if is_local else self.log_remote
        log_func("\n--- Portainer Token Yaradılır... ---")
        
        def logger(msg):
            log_func(msg)
            
        def task():
            setup_token = ""
            try:
                if is_local:
                    sudo_pass = self.gui.local_pass_entry.get().strip()
                    cmd = ["sudo", "-S", "docker", "logs", "portainer"]
                    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
                    out, _ = proc.communicate(input=sudo_pass + "\n", timeout=10)
                    for line in out.split('\n'):
                        if "setup_token=" in line:
                            setup_token = line.split("setup_token=")[1].strip()
                            break
                else:
                    user = self.gui.user_entry.get().strip()
                    key_path = self.gui.key_entry.get().strip()
                    ssh_cmd = ["ssh", "-o", "StrictHostKeyChecking=no", "-i", key_path, f"{user}@{ip}", "sudo docker logs portainer"]
                    creationflags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
                    proc = subprocess.run(ssh_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=10, creationflags=creationflags)
                    for line in proc.stdout.split('\n'):
                        if "setup_token=" in line:
                            setup_token = line.split("setup_token=")[1].strip()
                            break
            except Exception as e:
                logger(f"❌ Setup Token oxunarkən xəta: {e}")
                return

            if not setup_token:
                logger("⚠️ Setup Token tapılmadı (Portainer artıq konfiqurasiya olunub və ya işləmir).")
                return
                
            logger(f"✅ Setup Token tapıldı: {setup_token[:6]}...")
            
            # API Request
            try:
                url = f"http://{ip}:{port}/api/users/admin/init"
                payload = {"Username": "admin", "Password": "MasterDeploy12345", "SetupToken": setup_token}
                status, resp = self.send_json_request(url, "POST", payload)
                if status == 200:
                    logger("✅ Portainer admin parolu təyin olundu!")
                elif status == 409:
                    logger("ℹ️ Portainer artıq aktivləşdirilib.")
                else:
                    logger(f"❌ Xəta (Admin təyini): {resp}")
            except Exception as e:
                logger(f"❌ API qoşulma xətası: {e}")
                return
                
            # Get JWT Token
            try:
                url = f"http://{ip}:{port}/api/auth"
                payload = {"Username": "admin", "Password": "MasterDeploy12345"}
                status, resp = self.send_json_request(url, "POST", payload)
                if status == 200:
                    jwt = resp.get("jwt")
                    logger("✅ JWT Token alındı!")
                else:
                    logger("❌ Avtorizasiya xətası!")
                    return
            except Exception as e:
                logger(f"❌ API Auth xətası: {e}")
                return
                
            # Create API Token
            try:
                url = f"http://{ip}:{port}/api/users/2/tokens" # Portainer CE-də admin adətən ID 2-dir (bəzən 1)
                headers = {"Authorization": f"Bearer {jwt}"}
                payload = {"description": "MasterDeploy-Token"}
                status, resp = self.send_json_request(url, "POST", payload, headers)
                if status != 200:
                    # Alternativ olaraq ID 1-i yoxlayırıq
                    url = f"http://{ip}:{port}/api/users/1/tokens"
                    status, resp = self.send_json_request(url, "POST", payload, headers)
                    
                if status == 200:
                    token = resp.get("token")
                    logger("🎉 API Token uğurla yaradıldı!")
                    self.gui.root.after(0, lambda: self.show_token_window(token))
                else:
                    logger(f"❌ API Token yaradıla bilmədi: {resp}")
            except Exception as e:
                logger(f"❌ Token yaratma API xətası: {e}")
                
        threading.Thread(target=task, daemon=True).start()

    def send_json_request(self, url, method="GET", payload=None, extra_headers=None):
        req_headers = {"Content-Type": "application/json"}
        if extra_headers:
            req_headers.update(extra_headers)
            
        data = None
        if payload: data = json.dumps(payload).encode('utf-8')
        
        req = urllib.request.Request(url, data=data, headers=req_headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=30) as response:
                return response.status, json.loads(response.read().decode())
        except urllib.error.HTTPError as e:
            try:
                err_text = e.read().decode()
                return e.code, json.loads(err_text)
            except:
                return e.code, {"raw_error": err_text}
        except Exception as e:
            return 0, {"err": str(e)}

    def show_token_window(self, token):
        win = tk.Toplevel(self.gui.root)
        win.title("🔑 MasterDeploy Tokeni")
        win.geometry("500x200")
        win.configure(bg="#1E1E1E")
        win.grab_set()
        
        tk.Label(win, text="Portainer API Tokeniniz:", font=self.gui.font_title, bg="#1E1E1E", fg=ACCENT_COLOR).pack(pady=10)
        
        token_entry = tk.Entry(win, width=50, font=("Consolas", 10), bg=ENTRY_BG, fg="#00FF00", insertbackground="white", relief=tk.FLAT)
        token_entry.pack(pady=5, ipady=5)
        token_entry.insert(0, token)
        token_entry.config(state="readonly")
        
        def copy_btn():
            self.gui.root.clipboard_clear()
            self.gui.root.clipboard_append(token)
            messagebox.showinfo("Kopyalandı", "Token yaddaşa kopyalandı!", parent=win)
            win.destroy()
            
        self.gui.create_button(win, "📄 Kopyala və Bağla", BTN_ALL, copy_btn).pack(pady=10, ipady=4, ipadx=10)

    def relaunch_app(self):
        try:
            import sys
            self.log_local("\n🔄 Quraşdırıcı yenidən başladılır...")
            self.save_config()
            os.execv(sys.executable, ['python'] + sys.argv)
        except Exception as e:
            self.log_local(f"❌ Yenidən başlatma xətası: {e}")

    def install_local_docker(self):
        if os.name == 'nt':
            from tkinter import filedialog
            install_dir = filedialog.askdirectory(title="Docker Desktop-un Quraşdırılacağı Qovluğu Seçin (Məsələn: E:\\Docker)")
            if not install_dir:
                messagebox.showwarning("Ləğv edildi", "Qovluq seçilmədiyi üçün Docker quraşdırılması ləğv olundu.")
                return
                
            install_dir = os.path.normpath(install_dir)
            if install_dir.endswith(':') or install_dir.endswith(':\\') or install_dir.endswith(':/'):
                install_dir = os.path.join(install_dir, "Docker")
                
            self.log_local(f"\n--- YERLİ WINDOWS DOCKER QURAŞDIRILMASI BAŞLADI ---")
            self.log_local(f"Seçilmiş hədəf qovluq: {install_dir}")
            self.gui.toggle_local_buttons(tk.DISABLED)
            
            # Check if docker exists first
            # Check if docker exists on disk, path, or registry
            possible_paths = [
                "C:\\Program Files\\Docker\\Docker\\resources\\bin\\docker.exe",
                os.path.join(install_dir, "Docker\\resources\\bin\\docker.exe"),
                os.path.join(install_dir, "resources\\bin\\docker.exe")
            ]
            docker_exists = any(os.path.exists(p) for p in possible_paths)
            if not docker_exists:
                try:
                    subprocess.run(["docker", "--version"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True, creationflags=subprocess.CREATE_NO_WINDOW)
                    docker_exists = True
                except:
                    pass
            
            # Check registry uninstall entries
            reg_exists = False
            try:
                import winreg
                reg_path = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Docker Desktop"
                winreg.CloseKey(winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, reg_path, 0, winreg.KEY_READ))
                reg_exists = True
            except:
                pass
                
            if reg_exists:
                docker_exists = True
            
            force_install = False
            if docker_exists:
                msg_box_text = "Docker Desktop artıq sistemdə tapıldı."
                if reg_exists and not any(os.path.exists(p) for p in possible_paths):
                    msg_box_text = "Docker Desktop-un köhnə registry qalıqları tapıldı (fayllar yoxdur)."
                if messagebox.askyesno("Docker Desktop Mövcuddur", f"{msg_box_text}\nYenə də seçilmiş qovluğa ({install_dir}) yenidən təmiz quraşdırmaq istəyirsiniz?"):
                    force_install = True

            def task():
                try:
                    installer_path = os.path.join(os.environ.get("TEMP", "C:\\Temp"), "DockerDesktopInstaller.exe")
                    if docker_exists and not force_install:
                        self.log_local("✅ Docker Desktop artıq sistemdə mövcuddur. Yenidən quraşdırılma atlanır.")
                    else:
                        already_downloaded = False
                        if os.path.exists(installer_path) and os.path.getsize(installer_path) > 100000000:
                            already_downloaded = True
                            self.log_local("1. Docker Desktop yükləyicisi artıq diskdə mövcuddur. Yüklənmə atlanır.")
                            
                        if not already_downloaded:
                            self.log_local("1. Docker Desktop yükləyicisi internetdən çəkilir (təxminən 500-600 MB)...")
                            url = "https://desktop.docker.com/win/main/amd64/Docker%20Desktop%20Installer.exe"
                            
                            def download_progress(count, block_size, total_size):
                                percent = int(count * block_size * 100 / total_size)
                                if percent % 10 == 0:
                                    self.log_local(f"Yüklənir: {percent}% ...")
                                    
                            os.makedirs(os.path.dirname(installer_path), exist_ok=True)
                            urllib.request.urlretrieve(url, installer_path, reporthook=download_progress)
                            self.log_local("✅ Docker Desktop Installer uğurla yükləndi!")

                        if force_install:
                            self.log_local("⚠️ Köhnə Docker xidmətləri dayandırılır və qovluqlar təmizlənir...")
                            subprocess.run(["taskkill", "/F", "/IM", "Docker Desktop.exe"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                            subprocess.run(["net", "stop", "com.docker.service"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                            import shutil
                            for path_to_clean in ["C:\\ProgramData\\DockerDesktop", "C:\\Program Files\\Docker"]:
                                if os.path.exists(path_to_clean):
                                    try:
                                        shutil.rmtree(path_to_clean, ignore_errors=True)
                                    except:
                                        pass
                            
                            # Registry təmizliyi
                            try:
                                import winreg
                                reg_path = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"
                                key = winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, reg_path, 0, winreg.KEY_ALL_ACCESS)
                                winreg.DeleteKey(key, "Docker Desktop")
                                winreg.CloseKey(key)
                                self.log_local("✅ Köhnə Docker Registry qeydləri silindi!")
                            except Exception as reg_err:
                                self.log_local(f"⚠️ Registry silinərkən xəbərdarlıq (ola bilsin artıq yoxdur): {reg_err}")

                        self.log_local(f"2. Docker Desktop quraşdırıcısı ekranda açılır (Zəhmət olmasa ekrandakı pəncərədən quraşdırmanı tamamlayın)...")
                        install_cmd = [installer_path, "install", f"--installation-dir={install_dir}"]
                        proc = subprocess.run(install_cmd)
                        if proc.returncode == 0 or proc.returncode == 3010:
                            self.log_local("✅ Docker Desktop uğurla quraşdırıldı!")
                        else:
                            self.log_local(f"❌ Quraşdırma tamamlanmadı və ya ləğv olundu (Kod: {proc.returncode})")
                            self.gui.root.after(0, lambda: self.gui.toggle_local_buttons(tk.NORMAL))
                            return

                    self.log_local("3. Docker böyük imic yaddaşı (WSL data) seçilmiş diskə yönləndirilir...")
                    wsl_data_dir = os.path.join(install_dir, "DockerWSL")
                    os.makedirs(wsl_data_dir, exist_ok=True)
                    
                    subprocess.run(["wsl", "--shutdown"], creationflags=subprocess.CREATE_NO_WINDOW)
                    
                    self.log_local("Mövcud data export olunur...")
                    tar_file = os.path.join(wsl_data_dir, "docker-desktop-data.tar")
                    export_proc = subprocess.run(["wsl", "--export", "docker-desktop-data", tar_file], stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW)
                    
                    if export_proc.returncode == 0:
                        self.log_local("Köhnə registry qeydiyyatı silinir...")
                        subprocess.run(["wsl", "--unregister", "docker-desktop-data"], creationflags=subprocess.CREATE_NO_WINDOW)
                        self.log_local("Yeni diskə idxal (import) edilir...")
                        subprocess.run(["wsl", "--import", "docker-desktop-data", os.path.join(wsl_data_dir, "data"), tar_file, "--version", "2"], check=True, creationflags=subprocess.CREATE_NO_WINDOW)
                        if os.path.exists(tar_file):
                            os.remove(tar_file)
                        self.log_local("✅ Docker yaddaş qovluğu uğurla köçürüldü!")
                    else:
                        self.log_local("ℹ️ Yeni quraşdırma olduğu üçün standart data export-a ehtiyac qalmadı, data qovluğu yaradıldı.")
                    
                    self.log_local("🎉 DOCKER QURAŞDIRILMASI TAMAMLANDI!")
                    self.gui.root.after(0, lambda: messagebox.showinfo("Uğurlu", "Docker Desktop uğurla tənzimləndi!"))
                    
                except Exception as e:
                    self.log_local(f"❌ XƏTA: {e}")
                
                self.gui.root.after(0, lambda: self.gui.toggle_local_buttons(tk.NORMAL))
                
            threading.Thread(target=task, daemon=True).start()
            return
        else:
            self.run_local_task(self.get_cmd_docker)

    def install_local_wsl(self):
        if os.name != 'nt':
            messagebox.showinfo("Məlumat", "Bu funksiya yalnız Windows sistemləri üçündür!")
            return
            
        self.log_local(f"\n--- YERLİ WINDOWS LINUX (WSL) QURAŞDIRILMASI BAŞLADI ---")
        self.gui.toggle_local_buttons(tk.DISABLED)
        
        def task():
            try:
                self.log_local("1. WSL 2 statusu yoxlanılır...")
                wsl_check = subprocess.run(["wsl", "--status"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW)
                if wsl_check.returncode != 0:
                    self.log_local("WSL tapılmadı. WSL 2 quraşdırılması başladılır...")
                    subprocess.run(["wsl", "--install", "--no-launch"], check=True, creationflags=subprocess.CREATE_NO_WINDOW)
                    self.log_local("✅ WSL 2 uğurla aktivləşdirildi! Dəyişikliklərin aktiv olması üçün kompyuteri restart edin.")
                    self.gui.root.after(0, lambda: messagebox.showwarning("Yenidən Başladın", "WSL aktivləşdirildi. Kompyuterinizi restart etdikdən sonra Ubuntu-nu quraşdırın."))
                else:
                    self.log_local("✅ WSL 2 artıq aktivdir.")
                    
                    self.log_local("2. Ubuntu Distribütivi yoxlanılır...")
                    dist_check = subprocess.run(["wsl", "-l"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW)
                    
                    out_bytes = dist_check.stdout
                    try:
                        out_str = out_bytes.decode('utf-16-le', errors='ignore').lower()
                    except:
                        try:
                            out_str = out_bytes.decode('utf-16', errors='ignore').lower()
                        except:
                            try:
                                out_str = out_bytes.decode('utf-8', errors='ignore').lower()
                            except:
                                out_str = ""
                    
                    out_str_clean = "".join(out_str.split())
                    has_ubuntu = "ubuntu" in out_str_clean
                    
                    if dist_check.returncode != 0 or not has_ubuntu:
                        self.log_local("Ubuntu minimal Linux sistemi birbaşa endirilir və idxal (import) edilir...")
                        ps_command = (
                            "Write-Host 'Ubuntu arxivi yuklenir...'; "
                            "New-Item -ItemType Directory -Force -Path 'E:\\DockerWSL\\ubuntu' | Out-Null; "
                            "Invoke-WebRequest -Uri 'https://cloud-images.ubuntu.com/wsl/jammy/current/ubuntu-jammy-wsl-amd64-ubuntu22.04lts.rootfs.tar.gz' -OutFile 'E:\\DockerWSL\\ubuntu.tar.gz' -UseBasicParsing; "
                            "Write-Host 'Ubuntu WSL daxiline idxal (import) edilir...'; "
                            "wsl --import Ubuntu 'E:\\DockerWSL\\ubuntu' 'E:\\DockerWSL\\ubuntu.tar.gz' --version 2; "
                            "if (Test-Path 'E:\\DockerWSL\\ubuntu.tar.gz') { Remove-Item 'E:\\DockerWSL\\ubuntu.tar.gz' }; "
                            "Write-Host '✅ Ubuntu ugurla qurasdirildi!';"
                        )
                        subprocess.run(["cmd.exe", "/c", "start", "/max", "powershell.exe", "-NoExit", "-Command", ps_command], check=True)
                        self.log_local("⚠️ DİQQƏT: Yeni açılan PowerShell pəncərəsində yüklənmənin və idxalın bitməsini gözləyin, sonra proqramı Relaunch edib davam edin.")
                        self.gui.root.after(0, lambda: self.gui.toggle_local_buttons(tk.NORMAL))
                        return
                    else:
                        self.log_local("✅ Linux (Ubuntu) distribusiya artıq mövcuddur.")
                        self.gui.root.after(0, lambda: messagebox.showinfo("Məlumat", "Linux (Ubuntu) artıq sisteminizdə tam quruludur!"))
            except Exception as e:
                self.log_local(f"❌ XƏTA: {e}")
            self.gui.root.after(0, lambda: self.gui.toggle_local_buttons(tk.NORMAL))
            
        threading.Thread(target=task, daemon=True).start()
        return

if __name__ == "__main__":
    root = tk.Tk()
    backend = RemoteInstallerLogic()
    app = RemoteInstallerGUI(root, backend)
    root.mainloop()
