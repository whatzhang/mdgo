/**
 * ============================================================
 * pomodoro.js —— 番茄钟独立业务模块
 *
 * 由 main.html 抽出的番茄钟业务：音效、桌面提醒、localStorage 配置/会话持久化、
 * 截止时刻状态机、页面 UI 与切回页面后的提醒恢复。
 *
 * 依赖主页面已有的全局能力：TimerManager、safeLocalStorageGet/Set、showNotification、
 * isTauriVisit、switchToView、contentMain。
 * 所有原全局入口（onclick / frontend-bridge / schedule）继续通过 window 同名暴露。
 * ============================================================
 */
(function () {
    'use strict';
    // ========== 番茄钟：底层服务（SoundPlayer / Notifier / Store / Service，纯前端，Tauri 与本地 HTML 双模式兼容） ==========
    const POMODORO_CFG = {
        circumference: 2 * Math.PI * 45,
        storageKey: 'mdgo-pomodoro'
    };

    // ── 声音播放器：Web Audio 合成旋律（无需资源文件，双模式通用） ──
    const SoundPlayer = {
        _ctx: null,
        _ensureCtx() {
            if (!this._ctx) {
                const AC = window.AudioContext || window.webkitAudioContext;
                if (!AC) return null;
                this._ctx = new AC();
            }
            return this._ctx;
        },
        // 播放音符序列 [{f: 频率Hz, t: 起始偏移秒, d: 时长秒, g: 音量}]
        play(notes) {
            const ctx = this._ensureCtx();
            if (!ctx) return;
            if (ctx.state === 'suspended') ctx.resume().catch(() => { });
            const now = ctx.currentTime;
            notes.forEach(({ f, t = 0, d = 0.8, g = 0.12 }) => {
                try {
                    const osc = ctx.createOscillator();
                    const gain = ctx.createGain();
                    osc.connect(gain);
                    gain.connect(ctx.destination);
                    osc.type = 'sine';
                    osc.frequency.value = f;
                    const s = now + t;
                    gain.gain.setValueAtTime(0, s);
                    gain.gain.linearRampToValueAtTime(g, s + 0.02);
                    gain.gain.exponentialRampToValueAtTime(0.001, s + d);
                    osc.start(s);
                    osc.stop(s + d + 0.05);
                } catch (_) { }
            });
        },
        // 开始
        start() {
            this.play([
                { f: 523.25, t: 0, d: 1.0, g: 0.10 }
            ]);
        },
        // 暂停
        pause() {
            this.play([
                { f: 523.25, t: 0, d: 1.0, g: 0.10 }
            ]);
        },
        // 专注完成：C 大调上行和弦分解（明亮）
        playComplete() {
            this.play([
                { f: 523.25, t: 0 },
                { f: 659.25, t: 0.18 },
                { f: 783.99, t: 0.36 },
                { f: 1046.50, t: 0.54, d: 1.2 }
            ]);
        },
        // 休息结束：下行（柔和收尾）
        playBreakEnd() {
            this.play([
                { f: 1046.50, t: 0, g: 0.08 },
                { f: 783.99, t: 0.18, g: 0.08 },
                { f: 659.25, t: 0.36, g: 0.08 },
                { f: 523.25, t: 0.54, d: 1.0, g: 0.10 }
            ]);
        },
        // 按钮点击短提示（兼容原 paySound）
        beep() {
            this.play([
                { f: 523.25, t: 0, d: 0.4 },
                { f: 659.25, t: 0.12, d: 0.4 }
            ]);
        }
    };

    // ── 通知器：右下角提示 + 音乐 + 隐藏期待提醒（关键时间点触发） ──
    const PomodoroNotifier = {
        _pending: null,
        // 阶段完成提醒：右下角 toast + 播放音乐；页面隐藏（托盘/后台标签）时记录待提醒，可见时补发
        notify(mode) {
            const isFocus = mode === 'pomodoro';
            const text = isFocus ? '专注完成！休息一下吧' : '休息结束！准备开始工作';
            if (document.hidden) {
                // 页面隐藏：音频可能被挂起，记录待提醒并尽力播放
                this._pending = { text, isFocus };
                if (isFocus) SoundPlayer.playComplete(); else SoundPlayer.playBreakEnd();
                this._tryWebNotification(text);
                return;
            }
            showNotification(text, isFocus ? 'success' : 'info');
            if (isFocus) SoundPlayer.playComplete(); else SoundPlayer.playBreakEnd();
            this._tryWebNotification(text);
        },
        // 回到可见时补发隐藏期间错过的提醒
        flushPending() {
            if (!this._pending) return;
            const { text, isFocus } = this._pending;
            this._pending = null;
            showNotification(text, isFocus ? 'success' : 'info');
            if (isFocus) SoundPlayer.playComplete(); else SoundPlayer.playBreakEnd();
        },
        // 浏览器模式增强：Web Notification（需用户授权；Tauri 模式无权限则跳过）
        _tryWebNotification(text) {
            if (typeof Notification === 'undefined') return;
            try {
                if (Notification.permission === 'granted') {
                    new Notification('番茄钟', { body: text, silent: true });
                } else if (Notification.permission === 'default' && !isTauriVisit()) {
                    Notification.requestPermission().catch(() => { });
                }
            } catch (_) { }
        }
    };

    // ── 持久化：设置 + 截止时刻会话快照（刷新/重启后自动恢复） ──
    const PomodoroStore = {
        KEY: POMODORO_CFG.storageKey,
        SETTINGS_KEY: 'mdgo-pomodoro-settings',
        loadSettings() {
            const saved = safeLocalStorageGet(this.SETTINGS_KEY);
            if (!saved) return null;
            try { return JSON.parse(saved); } catch (_) { return null; }
        },
        saveSettings(settings) {
            safeLocalStorageSet(this.SETTINGS_KEY, JSON.stringify(settings));
        },
        loadSession() {
            const saved = safeLocalStorageGet(this.KEY);
            if (!saved) return null;
            try { return JSON.parse(saved); } catch (_) { return null; }
        },
        // running 时记录截止时刻 endAt；暂停时记录剩余 remainingMs
        saveSession(state) {
            safeLocalStorageSet(this.KEY, JSON.stringify({
                streak: state.streak,
                lastDate: new Date().toDateString(),
                running: state.isRunning,
                mode: state.mode,
                endAt: state.isRunning ? state.endAt : 0,
                remainingMs: state.isRunning ? 0 : state.timeLeft * 1000,
                totalMs: state.totalTime * 1000
            }));
        }
    };

    // ── 服务层：番茄钟状态机 + 截止时刻计时 + 自动衔接（纯逻辑，不触碰 DOM） ──
    const PomodoroService = {
        state: {
            mode: 'pomodoro',
            timeLeft: 25 * 60,   // 剩余秒数（running 时由 endAt - Date.now() 换算，后台节流不影响精度）
            totalTime: 25 * 60,
            isRunning: false,
            endAt: 0,            // 截止时刻时间戳（running 时有效）
            streak: 0
        },
        _render: null,           // UI 渲染回调（由 UI 层注入）
        _onPhaseComplete: null,  // 阶段完成动画回调（由 UI 层注入）

        // 启动/继续：注册截止时刻计时
        start() {
            if (this.state.isRunning) return;
            // 完成后重新开始：从头开启一个新的完整会话
            if (this.state.timeLeft <= 0) this.state.timeLeft = this.state.totalTime;
            this.state.endAt = Date.now() + this.state.timeLeft * 1000;
            this.state.isRunning = true;
            TimerManager.setDeadline('pomodoro', this.state.endAt,
                () => {   // onTick：换算剩余秒数并刷新 UI
                    this.state.timeLeft = Math.max(0, Math.ceil((this.state.endAt - Date.now()) / 1000));
                    if (this._render) this._render();
                },
                () => this.complete()
            );
            PomodoroStore.saveSession(this.state);
            if (this._render) this._render();
            SoundPlayer.start();
        },

        // 暂停：按截止时刻冻结剩余时间
        pause() {
            if (!this.state.isRunning) return;
            this.state.timeLeft = Math.max(0, Math.ceil((this.state.endAt - Date.now()) / 1000));
            this.state.isRunning = false;
            this.state.endAt = 0;
            TimerManager.clearDeadline('pomodoro');
            PomodoroStore.saveSession(this.state);
            if (this._render) this._render();
            SoundPlayer.pause();
        },

        toggle() {
            if (this.state.isRunning) this.pause();
            else this.start();
        },

        // 停止（保留剩余时间）
        stop() {
            this.state.isRunning = false;
            this.state.endAt = 0;
            TimerManager.clearDeadline('pomodoro');
            TimerManager.clearTimeout('pomodoroAuto');
        },

        // 重置：回到当前模式初始时长
        reset() {
            this.stop();
            this.state.timeLeft = this.state.totalTime;
            PomodoroStore.saveSession(this.state);
            if (this._render) this._render();
        },

        // 按指定时长与模式开始一个全新任务（供前端通信桥调用）。
        // 单任务语义：每次 start 前先关闭旧任务（含暂停未完成、自动衔接中的），
        // 系统同时只存在一个定时。此保证是业务内部逻辑，不暴露给模型。
        startWith(minutes, mode) {
            this.stop();   // 关闭旧任务：停止计时并取消自动衔接定时（pomodoroAuto）
            this.state.mode = mode === 'short' || mode === 'long' ? mode : 'pomodoro';
            this.state.totalTime = Math.max(1, Math.min(180, minutes || 25)) * 60;
            this.state.timeLeft = this.state.totalTime;
            PomodoroStore.saveSession(this.state);
            this.start();
        },

        // 切换模式（停止当前计时）
        switchMode(mode, settings) {
            this.stop();
            this.state.mode = mode;
            this.state.totalTime = settings[mode] * 60;
            this.state.timeLeft = this.state.totalTime;
            PomodoroStore.saveSession(this.state);
        },

        // 关键时间点：阶段完成（专注完成 / 休息结束）
        complete() {
            this.stop();
            // 完成即剩余时间归零（stop 保留剩余时间是"暂停/手动停止"语义，
            // 此处必须清零，否则 status 查询会残留最后一次 tick 的秒数）
            this.state.timeLeft = 0;
            const settings = pomodoroGetSettings();
            if (this.state.mode === 'pomodoro') {
                this.state.streak++;
                PomodoroStore.saveSession(this.state);
                PomodoroNotifier.notify('pomodoro');
                // 自动开始休息（每 4 个专注后长休息）
                if (settings.autoBreak) {
                    TimerManager.setTimeout('pomodoroAuto', () => {
                        if (!document.querySelector('.pomodoro-container')) return;
                        const next = this.state.streak % 4 === 0 ? 'long' : 'short';
                        this.switchMode(next, settings);
                        this.start();
                    }, 1500);
                }
            } else {
                PomodoroStore.saveSession(this.state);
                PomodoroNotifier.notify('break');
                // 自动开始专注
                if (settings.autoPomodoro) {
                    TimerManager.setTimeout('pomodoroAuto', () => {
                        if (!document.querySelector('.pomodoro-container')) return;
                        this.switchMode('pomodoro', settings);
                        this.start();
                    }, 1500);
                }
            }
            if (this._onPhaseComplete) this._onPhaseComplete();
            if (this._render) this._render();
        },

        // 从持久化快照恢复会话（刷新/重新打开番茄钟后）；返回是否恢复成功
        restore(cfg) {
            const s = PomodoroStore.loadSession();
            if (!s) return false;
            const today = new Date().toDateString();
            this.state.streak = s.lastDate === today ? (s.streak || 0) : 0;
            if (s.running && s.endAt) {
                const remain = s.endAt - Date.now();
                this.state.mode = s.mode || 'pomodoro';
                this.state.totalTime = s.totalMs ? Math.round(s.totalMs / 1000) : (cfg[s.mode] || 25) * 60;
                if (remain > 0) {
                    // 仍在运行：恢复模式并续跑
                    this.state.timeLeft = Math.max(1, Math.ceil(remain / 1000));
                    this.start();
                } else {
                    // 已到期（页面关闭期间错过）：直接进入完成流程
                    this.state.timeLeft = 0;
                    this.complete();
                }
                return true;
            }
            if (s.remainingMs) {
                // 上次为暂停状态：恢复暂停展示（不自动续跑）
                this.state.mode = s.mode || 'pomodoro';
                this.state.totalTime = s.totalMs ? Math.round(s.totalMs / 1000) : (cfg[s.mode] || 25) * 60;
                this.state.timeLeft = Math.max(1, Math.round(s.remainingMs / 1000));
                return true;
            }
            return false;
        }
    };

    function paySound() {
        SoundPlayer.beep();
    }

    // ========== 渲染 UI（入口函数名保持不变，模板/样式零改动） ==========
    function pomodoroGetSettings() {
        // 离开番茄钟视图时（DOM 不存在）读取持久化设置，避免默认值误判自动衔接
        if (!document.querySelector('.pomodoro-container')) {
            return PomodoroStore.loadSettings() ||
                { pomodoro: 25, short: 5, long: 15, autoBreak: true, autoPomodoro: false };
        }
        const getVal = id => {
            const el = document.getElementById(id);
            if (!el) return 25;
            const v = parseInt(el.value);
            return isNaN(v) ? 25 : Math.max(1, Math.min(60, v));
        };
        const isOn = id => {
            const el = document.getElementById(id);
            return el && el.classList.contains('on');
        };
        return {
            pomodoro: getVal('pomoPomodoro'),
            short: getVal('pomoShort'),
            long: getVal('pomoLong'),
            autoBreak: isOn('pomoAutoBreak'),
            autoPomodoro: isOn('pomoAutoPomodoro'),
        };
    }

    async function openPomodoro() {
        await switchToView(contentMain);
        contentMain.innerHTML = `
        <div class="pomodoro-container">
            <div class="pomodoro-mode-tabs">
                <button class="pomodoro-mode-tab active" data-mode="pomodoro" onclick="pomodoroSwitch('pomodoro')"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><polyline points="12 6 12 12 16 14"/></svg> 专注</button>
                <button class="pomodoro-mode-tab" data-mode="short" onclick="pomodoroSwitch('short')"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 8h1a4 4 0 0 1 0 8h-1"/><path d="M2 8h16v9a4 4 0 0 1-4 4H6a4 4 0 0 1-4-4V8z"/><line x1="6" y1="1" x2="6" y2="4"/><line x1="10" y1="1" x2="10" y2="4"/><line x1="14" y1="1" x2="14" y2="4"/></svg> 短休息</button>
                <button class="pomodoro-mode-tab" data-mode="long" onclick="pomodoroSwitch('long')"><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 9l9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><polyline points="9 22 9 12 15 12 15 22"/></svg> 长休息</button>
            </div>
            <div class="pomodoro-timer-wrapper" id="pomoTimerWrapper">
                <svg class="pomodoro-timer-svg" viewBox="0 0 100 100">
                    <circle class="pomodoro-timer-bg" cx="50" cy="50" r="45"/>
                    <circle class="pomodoro-timer-progress" id="pomoProgress" cx="50" cy="50" r="45" stroke-dasharray="${POMODORO_CFG.circumference}" stroke-dashoffset="0"/>
                </svg>
                <div class="pomodoro-timer-content">
                    <div class="pomodoro-timer-display" id="pomoDisplay">25:00</div>
                    <div class="pomodoro-timer-label" id="pomoLabel">准备开始专注</div>
                </div>
            </div>
            <div class="pomodoro-controls">
                <button class="pomodoro-btn pomodoro-btn-secondary" onclick="pomodoroReset();paySound()">
                    <svg class="pomodoro-btn-icon" viewBox="0 0 24 24" width="20" height="20"><path d="M12 4V1L8 5l4 4V6a6 6 0 1 1-6 6H4a8 8 0 1 0 8-8z"/></svg>
                    重置
                </button>
                <button class="pomodoro-btn pomodoro-btn-primary" id="pomoStartBtn" onclick="pomodoroToggle();paySound()">
                    <svg class="pomodoro-btn-icon" id="pomoStartIcon" viewBox="0 0 24 24" width="20" height="20"><path d="M8 5v14l11-7z"/></svg>
                    <span id="pomoStartText">开始</span>
                </button>
            </div>
            <div class="pomodoro-settings">
                <div class="pomodoro-settings-title">⚙️ 设置</div>
                <div class="pomodoro-settings-grid">
                    <div class="pomodoro-setting-group">
                        <label class="pomodoro-setting-label">专注时长</label>
                        <input type="number" class="pomodoro-setting-input" id="pomoPomodoro" value="25" min="1" max="60" onchange="pomodoroApplySettings()">
                        <div class="pomodoro-setting-desc">分钟</div>
                    </div>
                    <div class="pomodoro-setting-group">
                        <label class="pomodoro-setting-label">短休息</label>
                        <input type="number" class="pomodoro-setting-input" id="pomoShort" value="5" min="1" max="30" onchange="pomodoroApplySettings()">
                        <div class="pomodoro-setting-desc">分钟</div>
                    </div>
                    <div class="pomodoro-setting-group">
                        <label class="pomodoro-setting-label">长休息</label>
                        <input type="number" class="pomodoro-setting-input" id="pomoLong" value="15" min="1" max="60" onchange="pomodoroApplySettings()">
                        <div class="pomodoro-setting-desc">分钟</div>
                    </div>
                </div>
                <div class="pomodoro-toggles">
                    <div class="pomodoro-toggle-row">
                        <span class="pomodoro-toggle-label">自动开始休息</span>
                        <div class="pomodoro-toggle-switch on" id="pomoAutoBreak" onclick="pomodoroToggleSwitch(this)"></div>
                    </div>
                    <div class="pomodoro-toggle-row">
                        <span class="pomodoro-toggle-label">自动开始专注</span>
                        <div class="pomodoro-toggle-switch" id="pomoAutoPomodoro" onclick="pomodoroToggleSwitch(this)"></div>
                    </div>

                </div>
            </div>
        </div>`;
        // 应用持久化设置到输入控件（默认值兜底）
        const savedCfg = PomodoroStore.loadSettings();
        if (savedCfg) {
            const setVal = (id, v) => { const el = document.getElementById(id); if (el) el.value = v; };
            setVal('pomoPomodoro', savedCfg.pomodoro ?? 25);
            setVal('pomoShort', savedCfg.short ?? 5);
            setVal('pomoLong', savedCfg.long ?? 15);
            const setOn = (id, on) => { const el = document.getElementById(id); if (el) el.classList.toggle('on', !!on); };
            setOn('pomoAutoBreak', savedCfg.autoBreak !== false);
            setOn('pomoAutoPomodoro', savedCfg.autoPomodoro === true);
        }
        const cfg = pomodoroGetSettings();
        // 注入 UI 回调后恢复会话（运行中续跑 / 暂停展示 / 无会话则默认专注模式）
        PomodoroService._render = () => pomodoroUpdateUI();
        PomodoroService._onPhaseComplete = () => {
            const wr = document.getElementById('pomoTimerWrapper');
            if (wr) {
                wr.classList.add('pomodoro-timer-complete');
                setTimeout(() => wr.classList.remove('pomodoro-timer-complete'), 500);
            }
        };
        if (!PomodoroService.restore(cfg)) {
            PomodoroService.state.mode = 'pomodoro';
            PomodoroService.state.totalTime = cfg.pomodoro * 60;
            PomodoroService.state.timeLeft = PomodoroService.state.totalTime;
        }
        // 同步模式标签样式与完整 UI
        pomodoroSyncModeUI(PomodoroService.state.mode);
        pomodoroRefreshUI();
    }

    // 同步模式相关的 UI 样式（标签激活态/容器色调/进度条颜色/按钮色调/开关颜色）
    function pomodoroSyncModeUI(mode) {
        const modeClass = mode === 'short' ? 'short' : mode === 'long' ? 'long' : '';
        const container = document.querySelector('.pomodoro-container');
        if (container) {
            container.classList.remove('mode-pomodoro', 'mode-short', 'mode-long');
            container.classList.add('mode-' + mode);
        }
        document.querySelectorAll('.pomodoro-mode-tab').forEach(t => {
            t.classList.toggle('active', t.dataset.mode === mode);
            if (t.dataset.mode === mode) {
                t.classList.remove('short', 'long');
                if (modeClass) t.classList.add(modeClass);
            }
        });
        const prog = document.getElementById('pomoProgress');
        if (prog) prog.setAttribute('class', 'pomodoro-timer-progress' + (modeClass ? ' ' + modeClass : ''));
        const btn = document.getElementById('pomoStartBtn');
        if (btn) {
            btn.classList.remove('short-mode', 'long-mode');
            if (modeClass) btn.classList.add(modeClass + '-mode');
        }
        document.querySelectorAll('.pomodoro-toggle-switch.on').forEach(el => {
            el.classList.remove('short-color', 'long-color');
            if (modeClass) el.classList.add(modeClass + '-color');
        });
    }

    function destroyPomodoro() {
        // 只清理 UI 层；正在运行的计时由截止时刻继续驱动（后台运行需求）
        TimerManager.clearTimeout('pomodoroAuto');
        PomodoroStore.saveSession(PomodoroService.state);
        PomodoroService._render = null;
        PomodoroService._onPhaseComplete = null;
        document.title = '本地文档知识库';
    }

    // ========== 计时器入口（薄封装，委托服务层） ==========
    function pomodoroSwitch(mode) {
        PomodoroService.switchMode(mode, pomodoroGetSettings());
        pomodoroSyncModeUI(mode);
        pomodoroRefreshUI();
    }

    function pomodoroToggle() {
        PomodoroService.toggle();
        pomodoroRefreshUI();
    }

    function pomodoroStart() {
        PomodoroService.start();
        pomodoroRefreshUI();
    }

    function pomodoroPause() {
        PomodoroService.pause();
        pomodoroRefreshUI();
    }

    function pomodoroStop() {
        PomodoroService.stop();
        pomodoroRefreshUI();
    }

    function pomodoroComplete() {
        PomodoroService.complete();
        pomodoroRefreshUI();
    }

    function pomodoroReset() {
        PomodoroService.reset();
        pomodoroRefreshUI();
    }

    // 刷新全部 UI：按钮文案/图标/标签/运行态/进度/标题
    function pomodoroRefreshUI() {
        const st = PomodoroService.state;
        const wrap = document.getElementById('pomoTimerWrapper');
        if (wrap) wrap.classList.toggle('pomodoro-timer-running', st.isRunning);
        const stTxt = document.getElementById('pomoStartText');
        if (stTxt) {
            stTxt.textContent = st.isRunning ? '暂停'
                : (st.timeLeft > 0 && st.timeLeft < st.totalTime) ? '继续' : '开始';
        }
        const ic = document.getElementById('pomoStartIcon');
        if (ic) {
            ic.innerHTML = st.isRunning
                ? '<rect x="6" y="5" width="4" height="14" rx="1"/><rect x="14" y="5" width="4" height="14" rx="1"/>'
                : '<path d="M8 5v14l11-7z"/>';
        }
        const lb = document.getElementById('pomoLabel');
        if (lb) {
            if (st.isRunning) lb.textContent = st.mode === 'pomodoro' ? '专注中...' : '休息中...';
            else if (st.timeLeft > 0 && st.timeLeft < st.totalTime) lb.textContent = '已暂停';
            else lb.textContent = { pomodoro: '准备开始专注', short: '准备短休息', long: '准备长休息' }[st.mode] || '';
        }
        pomodoroUpdateUI();
    }

    function pomodoroUpdateUI() {
        const st = PomodoroService.state;
        const m = Math.floor(st.timeLeft / 60);
        const s = st.timeLeft % 60;
        const d = document.getElementById('pomoDisplay');
        if (d) d.textContent = `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
        const p = document.getElementById('pomoProgress');
        if (p) {
            p.style.strokeDashoffset = POMODORO_CFG.circumference * (1 - st.timeLeft / st.totalTime);
        }
        // 仅在番茄钟视图可见时更新标题，避免后台运行干扰其他视图标题
        if (document.querySelector('.pomodoro-container')) {
            document.title = st.isRunning
                ? `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')} - 番茄时钟`
                : '本地文档知识库';
        }
    }

    function pomodoroApplySettings() {
        if (!document.querySelector('.pomodoro-container')) return;
        const s = pomodoroGetSettings();
        PomodoroStore.saveSettings(s);
        const st = PomodoroService.state;
        st.totalTime = s[st.mode] * 60;
        // 运行中不打断计时，仅更新进度基准；未运行时重置剩余时间
        if (!st.isRunning) {
            st.timeLeft = st.totalTime;
            pomodoroRefreshUI();
        } else {
            pomodoroUpdateUI();
        }
    }

    function pomodoroToggleSwitch(el) {
        el.classList.toggle('on');
        pomodoroApplySettings();
    }

    // 回到可见时：补发隐藏期间错过的完成提醒，并校正后台节流后的显示
    document.addEventListener('visibilitychange', () => {
        if (document.hidden) return;
        PomodoroNotifier.flushPending();
        if (document.querySelector('.pomodoro-container')) {
            const st = PomodoroService.state;
            if (st.isRunning) st.timeLeft = Math.max(0, Math.ceil((st.endAt - Date.now()) / 1000));
            pomodoroUpdateUI();
        }
    });

    // 保持原内联 onclick、其它脚本（frontend-bridge.js / schedule.js）使用的全局名称不变。
    Object.assign(window, {
        POMODORO_CFG,
        SoundPlayer,
        PomodoroNotifier,
        PomodoroStore,
        PomodoroService,
        paySound,
        pomodoroGetSettings,
        openPomodoro,
        pomodoroSyncModeUI,
        destroyPomodoro,
        pomodoroSwitch,
        pomodoroToggle,
        pomodoroStart,
        pomodoroPause,
        pomodoroStop,
        pomodoroComplete,
        pomodoroReset,
        pomodoroRefreshUI,
        pomodoroUpdateUI,
        pomodoroApplySettings,
        pomodoroToggleSwitch,
    });
})();
