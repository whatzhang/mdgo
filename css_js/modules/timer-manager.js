/**
 * ============================================================
 * timer-manager.js —— 全局命名定时器与截止时刻计时管理器
 *
 * 由 main.html 抽出：命名 setInterval / setTimeout、暂停恢复、系统级定时器、
 * 基于截止时刻的防后台节流倒计时。不依赖主脚本业务状态。
 * 通过 window.TimerManager 暴露给 main.html 及 schedule.js、pomodoro.js 等模块。
 * ============================================================
 */
(function () {
    'use strict';

    // ===== 定时器管理器 =====
    // system=true 的定时器在页面切到后台时继续跑（比如定时任务通知），普通定时器会暂停
    const TimerManager = {
        timers: new Map(), // setInterval timers { id, callback, interval, system }
        timeoutTimers: new Map(), // setTimeout timers
        _paused: false, // 全局暂停状态

        // system=true: 页面隐藏时继续运行（如定时任务通知）
        set(name, callback, interval, system = false) {
            this.clear(name);
            const id = setInterval(callback, interval);
            this.timers.set(name, { id, callback, interval, system });
            return id;
        },
        setTimeout(name, callback, delay) {
            this.clearTimeout(name);
            const id = setTimeout(() => {
                this.timeoutTimers.delete(name);
                callback();
            }, delay);
            this.timeoutTimers.set(name, id);
            return id;
        },
        clear(name) {
            if (this.timers.has(name)) {
                clearInterval(this.timers.get(name).id);
                this.timers.delete(name);
            }
            this.clearTimeout(name);
        },
        clearTimeout(name) {
            if (this.timeoutTimers.has(name)) {
                clearTimeout(this.timeoutTimers.get(name));
                this.timeoutTimers.delete(name);
            }
        },
        clearAll() {
            this.timers.forEach((t) => clearInterval(t.id));
            this.timers.clear();
            this.timeoutTimers.forEach((id) => clearTimeout(id));
            this.timeoutTimers.clear();
        },
        has(name) {
            return this.timers.has(name) || this.timeoutTimers.has(name);
        },
        // 暂停指定定时器（非系统定时器）
        pause(name) {
            if (this.timers.has(name)) {
                const t = this.timers.get(name);
                if (!t.system) {
                    clearInterval(t.id);
                    t.id = null;
                }
            }
        },
        // 恢复指定定时器
        resume(name) {
            if (this.timers.has(name)) {
                const t = this.timers.get(name);
                if (t.id === null && !t.system) {
                    t.id = setInterval(t.callback, t.interval);
                }
            }
        },
        // 暂停所有非系统定时器
        pauseAll() {
            this._paused = true;
            this.timers.forEach((t) => {
                if (t.id !== null && !t.system) {
                    clearInterval(t.id);
                    t.id = null;
                }
            });
        },
        // 恢复所有定时器
        resumeAll() {
            this._paused = false;
            this.timers.forEach((t) => {
                if (t.id === null) {
                    t.id = setInterval(t.callback, t.interval);
                }
            });
        },
        // 获取当前暂停状态
        isPaused() {
            return this._paused;
        },
        // 获取所有系统级定时器名称
        getSystemTimers() {
            const systems = [];
            this.timers.forEach((t, name) => {
                if (t.system) systems.push(name);
            });
            return systems;
        },
        // ── 截止时刻计时（deadline）──
        // 基于 endAt 时间戳计时，页面隐藏/后台节流不影响精度（权威值 = endAt - Date.now()）。
        // 双保险唤醒：
        //   1. system 定时器（1s tick，页面隐藏时继续运行，对齐现有 TimerManager 设计）
        //   2. 一次性 setTimeout（非链式定时器，不受浏览器强节流影响，精确唤醒）
        // onTick(remainingMs) 每秒回调一次（隐藏时可能被节流）；到点后执行 onComplete()（只触发一次）。
        setDeadline(name, endAt, onTick, onComplete) {
            this.clearDeadline(name);
            if (endAt - Date.now() <= 0) {
                if (onComplete) onComplete();
                return;
            }
            let fired = false;
            const handler = () => {
                if (fired) return;
                const remaining = endAt - Date.now();
                if (remaining <= 0) {
                    fired = true;
                    this.clearDeadline(name);
                    if (onComplete) onComplete();
                } else if (onTick) {
                    onTick(remaining);
                }
            };
            // system 定时器：页面隐藏时继续 tick（节流只影响 onTick 频率，不影响精度）
            this.set(name, handler, 1000, true);
            // 一次性精确唤醒（到点必然触发 onComplete，最多受 1s 后台节流影响）
            this.timeoutTimers.set(name + ':dl', setTimeout(handler, endAt - Date.now()));
        },
        clearDeadline(name) {
            this.clear(name);
            if (this.timeoutTimers.has(name + ':dl')) {
                clearTimeout(this.timeoutTimers.get(name + ':dl'));
                this.timeoutTimers.delete(name + ':dl');
            }
        },
        hasDeadline(name) {
            return this.timers.has(name) || this.timeoutTimers.has(name + ':dl');
        }
    };

    window.TimerManager = TimerManager;
})();
