/**
 * ===== 日程模块（css_js/modules/js/workspace/schedule.js） =====
 * 【职责】日程功能的前端展示层：ScheduleService 门面（IPC 调 Rust 引擎）+ 日历渲染 + 提醒 UI。
 * 【数据逻辑】全部在 Rust core::schedule（CRUD 校验 / Cron 展开 / 冲突 / 提醒判定与调度 / 农历节假日），
 *            前端只做展示；到点提醒由 Rust 调度器经 schedule:reminder 事件推送，本模块监听弹窗。
 * 【依赖的全局服务】（来自 main.html 主脚本，加载顺序：主脚本 → 本模块）
 *   - window.__TAURI__ / currentRootPath / showNotification / TimerManager / switchToView
 *   - Lunar（lunar.min.js 全局）/ paySound / escapeHtml / markedMd
 */
const HOLIDAY_SOURCES = [
    (year) => `https://cdn.jsdelivr.net/gh/NateScarlet/holiday-cn@master/${year}.json`,
    (year) => `https://fastly.jsdelivr.net/gh/NateScarlet/holiday-cn@master/${year}.json`,
    (year) => `https://raw.githubusercontent.com/NateScarlet/holiday-cn/master/${year}.json`,
];
const HOLIDAY_CACHE_VERSION = 2;

function _saveLunarCache() {
    try {
        const payload = { _expire: Date.now() + CACHE_EXPIRE_DAYS * 86400000, data: _lunarCache };
        safeLocalStorageSet(LUNAR_CACHE_KEY, JSON.stringify(payload));
    } catch (e) { /* ignore quota */
    }
}
// 仅在缓存有变更时保存，在渲染/导航完成后调用
function _flushLunarCache() {
    if (_lunarCacheDirty) {
        _lunarCacheDirty = false;
        _saveLunarCache();
    }
}

// localStorage → 农历缓存
function _loadLunarCache() {
    try {
        const raw = safeLocalStorageGet(LUNAR_CACHE_KEY);
        if (!raw) return false;
        const payload = JSON.parse(raw);
        if (!payload || payload._expire < Date.now()) {
            localStorage.removeItem(LUNAR_CACHE_KEY);
            return false;
        }
        const data = payload.data || {};
        // 验证缓存有效性：至少有一条记录的 lunarDay 非空，否则判定为脏数据丢弃
        const keys = Object.keys(data);
        if (keys.length > 0) {
            const first = data[keys[0]];
            if (!first.lunarDay) {
                console.warn('⚠ 农历缓存数据无效（lunarDay 为空），已丢弃');
                localStorage.removeItem(LUNAR_CACHE_KEY);
                return false;
            }
        }
        _lunarCache = data;
        return true;
    } catch (e) {
        return false;
    }
}

// 节假日缓存 → localStorage
function _saveHolidayCache(year, data) {
    try {
        const payload = {
            _year: year,
            _expire: Date.now() + CACHE_EXPIRE_DAYS * 86400000,
            _source: 'holiday-cn',
            _version: HOLIDAY_CACHE_VERSION,
            holiday: data,
        };
        safeLocalStorageSet(HOLIDAY_CACHE_KEY, JSON.stringify(payload));
    } catch (e) { /* ignore quota */
    }
}

// localStorage → 节假日缓存
function _loadHolidayCache(year) {
    try {
        const raw = safeLocalStorageGet(HOLIDAY_CACHE_KEY);
        if (!raw) return false;
        const payload = JSON.parse(raw);
        if (!payload || payload._expire < Date.now() || payload._year !== year
            || payload._source !== 'holiday-cn' || payload._version !== HOLIDAY_CACHE_VERSION) {
            localStorage.removeItem(HOLIDAY_CACHE_KEY);
            return false;
        }
        _holidayCache = payload.holiday || {};
        _holidayCache._year = year;
        return true;
    } catch (e) {
        return false;
    }
}

/** 加载某年节假日（优先走缓存，没有再请求 holiday-cn 的多个镜像）。 */
async function _ensureHolidayData(year) {
    if (_holidayCache && _holidayCache._year === year) return true;
    if (_loadHolidayCache(year)) return true;
    if (_holidayLoading) {
        await _holidayLoading;
        if (_holidayCache && _holidayCache._year === year) return true;
    }
    _holidayLoading = (async () => {
        for (const buildUrl of HOLIDAY_SOURCES) {
            const url = buildUrl(year);
            try {
                const resp = await fetch(url, { cache: 'no-store' });
                if (!resp.ok) continue;
                const result = await resp.json();
                const days = result && Array.isArray(result.days) ? result.days : null;
                if (!days) continue;
                const normalized = {};
                for (const item of days) {
                    if (!item || typeof item.date !== 'string' || !item.date.startsWith(`${year}-`)) continue;
                    normalized[item.date] = {
                        name: item.name || '',
                        holiday: item.isOffDay === true,
                        date: item.date,
                    };
                }
                if (!Object.keys(normalized).length) continue;
                _holidayCache = normalized;
                _holidayCache._year = year;
                _saveHolidayCache(year, normalized);
                return true;
            } catch (e) {
                console.warn('节假日数据源加载失败:', url, e);
            }
        }
        console.warn('节假日数据加载失败：所有数据源均不可用');
        return false;
    })();
    await _holidayLoading;
    _holidayLoading = false;
    return !!(_holidayCache && _holidayCache._year === year);
}

/** 获取某天的农历信息 + 节假日 */
function _getDayLunarInfo(year, month, day) {
    const key = `${year}-${String(month).padStart(2, '0')}-${String(day).padStart(2, '0')}`;
    let info = _lunarCache[key];
    if (!info) {
        info = { lunarDay: '', lunarMonth: '', festival: '', holiday: null, isHoliday: false, isWeekend: false };
        // 先获取农历基础数据
        try {
            if (typeof Lunar !== 'undefined') {
                const lunar = Lunar.fromDate(new Date(year, month - 1, day));
                info.lunarDay = lunar.getDayInChinese();
                if (info.lunarDay === '初一') {
                    info.lunarMonth = (lunar.isLeapMonth() ? '闰' : '') + lunar.getMonthInChinese() + '月';
                }
                info._lunarFestivals = [...lunar.getFestivals(), ...lunar.getOtherFestivals()];
            }
        } catch (e) { /* ignore */
        }
        _lunarCache[key] = info;
        _lunarCacheDirty = true;
    }

    // 节假日状态始终基于当前 _holidayCache 重新计算，不把旧结果永久固化在农历缓存里。
    const d = new Date(year, month - 1, day);
    const dow = d.getDay();
    const isWeekend = (dow === 0 || dow === 6);
    info.isWeekend = isWeekend;

    const h = _holidayCache && _holidayCache[key];
    if (h) {
        info.holiday = h;
        info.isHoliday = h.holiday === true;
        // API 有数据时，农历节日不要覆盖（避免端午节假期每天都显示"端午节"）
        info.festival = '';
    } else {
        info.holiday = null;
        info.isHoliday = isWeekend;
        // 仅当 API 无数据时，使用农历节日
        info.festival = info._lunarFestivals && info._lunarFestivals.length > 0 ? info._lunarFestivals[0] : '';
    }
    return info;
}

/** 加载指定年份的节假日数据，完成后重绘当前日历（跨年切换时也能及时刷新）。 */
function _refreshHolidayYear(year) {
    _ensureHolidayData(year).then((ok) => {
        if (!ok || todoCurrentDate.getFullYear() !== year) return;
        todoRenderAll();
        _flushLunarCache();
    });
}

/** 格式化农历显示文本（仅农历数据，不含 API 节假日名） */
function _formatLunarLabel(info) {
    if (info.festival) return info.festival;
    if (info.lunarMonth) return info.lunarMonth;  // 初一显示"正月"等
    return info.lunarDay;                          // 初二、初三...
}

/** 获取节假日名称 */
function _getHolidayName(info) {
    if (!info.holiday || info.holiday.holiday !== true) return '';
    return info.holiday.name || '';
}

/** 判断某天是否为休息日（周末或法定假日，排除调休上班日） */
function _isRestDay(info) {
    if (info.holiday) return info.holiday.holiday === true;
    return info.isWeekend;
}

/* ==================== 日历应用逻辑 ==================== */
// ====== ScheduleService：日程数据门面（Tauri 模式经 IPC 调 Rust 引擎，前端只做展示） ======
// 全部数据逻辑（CRUD 校验 / Cron 展开 / 冲突检测 / 提醒计算 / 农历节假日）在 Rust core::schedule，
// 前端经本门面取数与提交，内存 todoEvents 仅作渲染镜像（Rust 存储为唯一事实源）。
const ScheduleService = {
    _invoke(name, args) {
        return window.__TAURI__.core.invoke(name, args);
    },
    list: (dirPath) => window.__TAURI__.core.invoke('schedule_list', { dirPath }),
    get: (dirPath, id) => window.__TAURI__.core.invoke('schedule_get', { dirPath, id }),
    add: (dirPath, input) => window.__TAURI__.core.invoke('schedule_add', { dirPath, input }),
    update: (dirPath, id, input) => window.__TAURI__.core.invoke('schedule_update', { dirPath, id, input }),
    remove: (dirPath, id) => window.__TAURI__.core.invoke('schedule_remove', { dirPath, id }),
    eventsOnDate: (dirPath, date) => window.__TAURI__.core.invoke('schedule_events_on_date', { dirPath, date }),
    conflicts: (dirPath, start, end, ignoreId) => window.__TAURI__.core.invoke('schedule_conflicts', { dirPath, start, end, ignoreId }),
    lunar: (dirPath, date) => window.__TAURI__.core.invoke('schedule_lunar', { dirPath, date }),
    nextAvailable: (dirPath, durationMinutes, startAfter, skipRestDays) => window.__TAURI__.core.invoke('schedule_next_available', { dirPath, durationMinutes, startAfter, skipRestDays }),
    setActiveDir: (dirPath) => window.__TAURI__.core.invoke('schedule_set_active_dir', { dirPath }),
    clearActiveDir: () => window.__TAURI__.core.invoke('schedule_clear_active_dir'),
};

async function openCalendar() {
    await switchToView(calendarContainer, 'flex');
    // 尝试从 localStorage 加载农历缓存
    _loadLunarCache();
    // 异步加载当年节假日数据（优先 localStorage）
    const year = new Date().getFullYear();
    _refreshHolidayYear(year); // 初始渲染完成后持久化农历缓存
    todoInit();
    const timeDisplay = calendarContainer.querySelector('#todo-display-time');
    if (timeDisplay) {
        TimerManager.set('todo-display-time', () => {
            // 空闲时不更新时间，减少 CPU 占用
            if (!isIdle()) {
                todoUpdateModalTime(timeDisplay);
            }
        }, 1000);
    }
}

// 状态管理
let todoCurrentDate = new Date();
let todoCurrentView = 'month';
let todoSelectedDate = new Date();
let todoEditingEvent = null;
let todoSelectedColor = 'blue';
let todoMiniCalendarDate = new Date();
todoMiniCalendarDate.setDate(1); // 迷你日历初始化为当月第一天
let todoEventSource = null; // SSE 连接实例
let _todoGanttOpen = false; // 甘特图视图是否打开（与日历视图互斥）
let _todoEventsCache = null; // 按日期排序的事件缓存
let todoLastCheckTime = 0; // 上次检查时间（用于去重）
const _remindedEventIds = new Set(); // 已提醒的事件 ID（防止重复弹窗）

/** 颜色配置映射表 - 统一管理所有颜色相关样式 */
const TODO_COLORS = {
    blue: { primary: '#3370FF', light: '#E8F0FE', weekBg: '#3370FF', monthBg: '#E8F0FE', monthText: '#3370FF' },
    purple: { primary: '#7B61FF', light: '#F0EBFF', weekBg: '#7B61FF', monthBg: '#F0EBFF', monthText: '#7B61FF' },
    green: { primary: '#10B981', light: '#D1FAE5', weekBg: '#10B981', monthBg: '#D1FAE5', monthText: '#059669' },
    orange: { primary: '#F59E0B', light: '#FFEDD5', weekBg: '#F59E0B', monthBg: '#FFEDD5', monthText: '#EA580C' },
    red: { primary: '#EF4444', light: '#FEE2E2', weekBg: '#EF4444', monthBg: '#FEE2E2', monthText: '#DC2626' },
    agent: { primary: '#0D9488', light: '#CCFBF1', weekBg: '#0D9488', monthBg: '#CCFBF1', monthText: '#0F766E' }
};

// 日程事件数据（从本地 JSON 文件加载，默认为空）
let todoEvents = [];

/**
 * 解析 Cron 表达式的分钟和小时部分
 * 支持: * , - /step 格式
 * @param {string} field - Cron 字段（如 *, *\/5, 1,2,3, 1-5）
 * @param {number} min - 最小值
 * @param {number} max - 最大值
 * @returns {number[]} 匹配的值列表
 */
function _parseCronField(field, min, max) {
    const result = new Set();
    const parts = field.split(',');
    for (const part of parts) {
        const trimmed = part.trim();
        if (trimmed === '*') {
            for (let i = min; i <= max; i++) result.add(i);
        } else if (trimmed.startsWith('*/')) {
            const step = parseInt(trimmed.slice(2), 10);
            if (step > 0) for (let i = min; i <= max; i += step) result.add(i);
        } else if (trimmed.includes('-')) {
            const [s, e] = trimmed.split('-').map(Number);
            for (let i = Math.max(min, s); i <= Math.min(max, e); i++) result.add(i);
        } else {
            const n = parseInt(trimmed, 10);
            if (!isNaN(n) && n >= min && n <= max) result.add(n);
        }
    }
    return [...result].sort((a, b) => a - b);
}

// 展开 cron 日程到指定日期，生成虚拟事件
function _expandCronEventsForDate(todoE, date) {
    if (!todoE.cron) return [];

    const p = todoE._cronParsed;
    const startDate = todoE.start instanceof Date ? todoE.start : new Date(todoE.start);
    const endDate = todoE.end instanceof Date ? todoE.end : new Date(todoE.end);

    // 只处理当天在区间内的日期
    const dayStart = new Date(date);
    dayStart.setHours(0, 0, 0, 0);
    const dayEnd = new Date(date);
    dayEnd.setHours(23, 59, 59, 999);
    if (dayEnd < startDate || dayStart > endDate) return [];

    // 使用缓存的 parsed 字段做 O(1) 日月匹配，避免 _parseCronField 重复解析
    if (p) {
        const targetMonth = date.getMonth() + 1;
        const targetDay = date.getDate();
        const targetDow = date.getDay();
        if (!p.allMon && !p._months.has(targetMonth)) return [];
        if (!p.allDay && !p._days.has(targetDay)) return [];
        if (!p.allDow && !p._dows.has(targetDow) && !(targetDow === 0 && p._dows.has(7))) return [];
    } else {
        // 无缓存时回退到原始解析方式
        const cronParts = todoE.cron.trim().split(/\s+/);
        if (cronParts.length < 5) return [];
        const [minField, hourField, domField, monthField, dowField] = cronParts;
        const targetMonth = date.getMonth() + 1;
        if (!_parseCronField(monthField, 1, 12).includes(targetMonth)) return [];
        const targetDay = date.getDate();
        if (!_parseCronField(domField, 1, 31).includes(targetDay)) return [];
        const targetDow = date.getDay();
        // 周字段统一 0-7（0 与 7 均为周日），与 Rust cron crate / _findNextCronTime 一致
        const dowHits = _parseCronField(dowField, 0, 7);
        if (!dowHits.includes(targetDow) && !(targetDow === 0 && dowHits.includes(7))) return [];
    }

    // 当天的实际区间（取 start~end 和 当天的交集）
    const rangeStart = dayStart > startDate ? dayStart : startDate;
    const rangeEnd = dayEnd < endDate ? dayEnd : endDate;

    let hours, minutes;
    if (p) {
        hours = [...p._hours];
        minutes = [...p._mins];
    } else {
        const cronParts = todoE.cron.trim().split(/\s+/);
        hours = _parseCronField(cronParts[1], 0, 23);
        minutes = _parseCronField(cronParts[0], 0, 59);
    }

    const events = [];
    const baseTime = new Date(date);
    for (let hi = 0; hi < hours.length; hi++) {
        const h = hours[hi];
        for (let mi = 0; mi < minutes.length; mi++) {
            const m = minutes[mi];
            const eventTime = new Date(baseTime);
            eventTime.setHours(h, m, 0, 0);
            if (eventTime >= rangeStart && eventTime <= rangeEnd) {
                events.push({ ...todoE, _isCronVirtual: true, _cronTime: eventTime });
            }
        }
    }
    // 高频定时 Agent 任务：单日只渲染前 23 个实例，再加一条聚合提示，避免月视图
    // 被每分钟任务放大成数万节点。普通日程 Cron 保持既有行为。
    if (todoE._isAgentTask && events.length > 24) {
        const total = events.length;
        const visible = events.slice(0, 23);
        const aggregate = { ...events[23], _agentAggregated: true, _agentAggregatedCount: total };
        aggregate.title = `… ${todoE.title} 当天共 ${total} 次（已截断显示）`;
        visible.push(aggregate);
        return visible;
    }
    return events;
}

// 按日期缓存 getEventsForDate 结果，todoEvents 变更或切换月份时失效
let _eventsByDateCache = null;
let _eventsByDateCacheKey = '';
let _eventsCacheVersion = 0;            // 递增计数器，todoEvents 变更时 +1

/** 判断是否为"稍后提醒"临时事件（界面一律不显示）：
 *  - 会话内：`_isSnoozed` 标记（新版前端定时器实现不落库，仅兼容旧流程）
 *  - 存量/任何来源：标题 `[稍后提醒] ` 前缀（旧版本曾落库产生，重启后标记丢失仍能识别）
 */
function _isSnoozeReminderEvent(todoE) {
    return !!todoE && (todoE._isSnoozed === true || (typeof todoE.title === 'string' && todoE.title.startsWith('[稍后提醒]')));
}

/**
 * 获取指定日期的所有事件（含 Cron 展开的虚拟事件）
 * @param {Date} date
 * @returns {Array} 排序后的事件列表
 */
function getEventsForDate(date) {
    // 使用缓存：以版本号为 key（_eventsCacheVersion 在 todoEvents 变更时递增）
    const verKey = `${_eventsCacheVersion}`;
    const dateKey = date.toDateString();
    if (_eventsByDateCache && _eventsByDateCacheKey === verKey && _eventsByDateCache.has(dateKey)) {
        return _eventsByDateCache.get(dateKey);
    }
    // 普通事件（非 cron 事件），按 start 日期匹配，排除稍后提醒临时事件
    const normalEvents = todoEvents.filter(todoE => !_isSnoozeReminderEvent(todoE) && !todoE.cron && todoIsSameDay(todoE.start, date));
    // Cron 事件展开为虚拟事件，排除稍后提醒临时事件
    const cronEvents = todoEvents
        .filter(todoE => !_isSnoozeReminderEvent(todoE) && todoE.cron)
        .flatMap(todoE => _expandCronEventsForDate(todoE, date));

    const result = [...normalEvents, ...cronEvents].sort((a, b) => {
        const aTime = a._cronTime || a.start;
        const bTime = b._cronTime || b.start;
        return aTime - bTime;
    });
    // 存入缓存
    if (!_eventsByDateCache || _eventsByDateCacheKey !== verKey) {
        _eventsByDateCache = new Map();
        _eventsByDateCacheKey = verKey;
    }
    _eventsByDateCache.set(dateKey, result);
    return result;
}
/** 使事件缓存失效，在 todoEvents 变更后调用 */
function _invalidateEventsCache() {
    _eventsByDateCache = null;
    _eventsByDateCacheKey = '';
    _eventsCacheVersion++;                  // 递增版本号，让所有缓存失效
}
function validateScheduleTime(start, end) {
    var now = new Date();
    if (end <= start) return '结束时间必须晚于开始时间';
    if (end < now) return '结束时间不能早于当前时间';
    return null;
}
function generateEventId() {
    return `${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}
function todo$(id) {
    return document.getElementById(id);
}
// 初始化
let _todoEarlyInitialized = false;
let _todoModalClickBound = false;
let _todoAgentTasks = [];
let _todoAgentRuns = [];
let _todoAgentRefreshSeq = 0;
let _todoAgentEventBound = false;

async function todoInit() {
    // 如果已通过 todoEarlyInit 初始化过，只需确保 SSE 连接和渲染
    if (!_todoEarlyInitialized) {
        await todoLoadFromFile();
        await todoRefreshAgentTasks();
    }
    todoRenderAll();
    // 系统级定时器：页面隐藏时继续运行，确保时间线实时更新
    TimerManager.set('todoTimeline', todoRenderCurrentTimeLine, 60000, true);
    // 点击遮罩关闭（只绑定一次）
    if (!_todoModalClickBound) {
        const modal = todo$('todo-modal');
        if (modal) {
            modal.addEventListener('click', (todoEv) => {
                if (todoEv.target === modal) todoCloseModal();
            });
            _todoModalClickBound = true;
        }
    }
    todoBindCronPresets();
    if (!_todoEarlyInitialized) {
        todoStartLocalScheduler();
        _todoEarlyInitialized = true;
    }
}

/** 清理日历 UI 定时器，并复位日程初始化状态（目录切换时调用）：
 *  1. 清 UI 定时器；
 *  2. 通知 Rust 调度器清除 active_dir（旧目录提醒停止触发）；
 *  3. 复位 _todoEarlyInitialized，使切换后的 initAll → todoEarlyInit
 *     重新加载新目录日程并 setActiveDir(新目录)。
 */
function todoDestroy() {
    if (TimerManager.has('todoTimeline')) {
        TimerManager.clear('todoTimeline');
    }
    TimerManager.clear('todo-display-time');
    TimerManager.clear('todoModalTime');
    todoStopLocalScheduler();
    _todoEarlyInitialized = false;
    // 离开日历页：收起悬浮面板，避免残留在其他页面上方
    if (typeof _todoPopoverHide === 'function') _todoPopoverHide(true);
}

function todoRenderAll() {
    // 甘特图打开时只重绘甘特图（与日历视图互斥）
    if (typeof _todoGanttOpen !== 'undefined' && _todoGanttOpen) {
        todoRenderGantt();
        return;
    }
    // 重渲染会移除旧的事件节点，悬浮面板的锚点随之失效 → 先收起
    if (typeof _todoPopoverHide === 'function') _todoPopoverHide(true);
    todoUpdateHeader();
    todoRenderMiniCalendar();
    // 只渲染当前可见视图，减少不必要的 DOM 操作
    if (todoCurrentView === 'month') todoRenderMonthView();
    else if (todoCurrentView === 'week') todoRenderWeekView();
    else todoRenderDayView();
    if (_todoScheduleTab === 'today') todoRenderTodayEvents();
    else todoRenderHistoryEvents();
    todoRenderCurrentTimeLine();
}

/** 时段标题：月=2026年12月；周=12月1日 – 12月7日；日=2026年12月5日 周六
 *  日历顶栏与甘特图共用同一套表现形式 */
function todoPeriodTitle(date, scale) {
    const d = date instanceof Date ? new Date(date) : new Date(date);
    if (scale === 'week') {
        const offset = (d.getDay() + 6) % 7; // 周一=0
        const start = new Date(d.getFullYear(), d.getMonth(), d.getDate() - offset);
        const end = new Date(start.getFullYear(), start.getMonth(), start.getDate() + 6);
        return `${start.getMonth() + 1}月${start.getDate()}日 – ${end.getMonth() + 1}月${end.getDate()}日`;
    }
    if (scale === 'day') {
        return `${d.getFullYear()}年${d.getMonth() + 1}月${d.getDate()}日 周${'日一二三四五六'[d.getDay()]}`;
    }
    return `${d.getFullYear()}年${d.getMonth() + 1}月`;
}

// 更新顶部日期显示（按当前视图显示精确到月/周/日）
function todoUpdateHeader() {
    const el = todo$('todo-currentDate');
    if (el) el.textContent = todoPeriodTitle(todoCurrentDate, todoCurrentView);
}

function _monOffset(date) {
    // 返回周一=0, 周二=1, ..., 周日=6
    return (date.getDay() + 6) % 7;
}

// 渲染迷你日历（使用文档片段优化性能）
function todoRenderMiniCalendar() {
    const year = todoMiniCalendarDate.getFullYear();
    const month = todoMiniCalendarDate.getMonth();
    const monthEl = todo$('todo-miniCalendarMonth');
    if (monthEl) monthEl.textContent = `${year}年${month + 1}月`;
    const grid = todo$('todo-miniCalendar');
    if (!grid) return;
    grid.innerHTML = '';
    const fragment = document.createDocumentFragment();
    const firstDay = new Date(year, month, 1);
    const lastDay = new Date(year, month + 1, 0);
    const startPadding = _monOffset(firstDay);
    const daysInMonth = lastDay.getDate();
    const today = new Date();
    // 周标签行
    const dayLabels = ['周一', '周二', '周三', '周四', '周五', '周六', '周日'];
    dayLabels.forEach(d => {
        const el = document.createElement('div');
        el.className = 'todo-day-label';
        el.textContent = d;
        fragment.appendChild(el);
    });
    // 上个月填充
    const prevMonthDays = new Date(year, month, 0).getDate();
    for (let i = startPadding - 1; i >= 0; i--) {
        const el = document.createElement('div');
        el.className = 'todo-mini-day todo-other-month';
        el.textContent = prevMonthDays - i;
        fragment.appendChild(el);
    }
    // 本月天数
    for (let day = 1; day <= daysInMonth; day++) {
        const date = new Date(year, month, day);
        const el = document.createElement('div');
        el.className = 'todo-mini-day';
        // 农历/节假日
        const lunarInfo = _getDayLunarInfo(year, month + 1, day);
        const lunarLabel = _formatLunarLabel(lunarInfo);
        const holidayName = _getHolidayName(lunarInfo);
        const isRest = _isRestDay(lunarInfo);
        const isWorkday = lunarInfo.holiday && lunarInfo.holiday.holiday === false;
        const dow = date.getDay(); // 0=周日, 6=周六
        const isWeekend = (dow === 0 || dow === 6);
        // 决定显示标签：节日名（仅非周末法定假日）或其他用农历
        const displayLabel = (holidayName && !isWeekend) ? holidayName : lunarLabel;
        const showHolidayName = displayLabel === holidayName;  // 是否正在显示节日名
        if (isRest) el.classList.add('todo-rest-day');
        if (isWeekend) el.classList.add('todo-weekend');
        if (isWorkday) el.classList.add('todo-work-day');
        if (todoIsSameDay(date, today)) el.classList.add('todo-today');
        if (todoIsSameDay(date, todoSelectedDate)) el.classList.add('todo-selected');
        if (todoHasEvent(date)) el.classList.add('todo-has-event');
        // 迷你日历标签 + 标记
        let lunarHtml = '';
        if (displayLabel) {
            // 休息日且未显示节日名时→(休)；调休上班日→(班)；节日名直接显示不加后缀
            if (isRest) {
                lunarHtml = `<span class="todo-mini-lunar">${displayLabel}<span class="todo-rest-tag">休</span></span>`;
            } else if (isWorkday) {
                lunarHtml = `<span class="todo-mini-lunar">${displayLabel}<span class="todo-work-tag">班</span></span>`;
            } else {
                lunarHtml = `<span class="todo-mini-lunar">${displayLabel}</span>`;
            }
        }
        el.innerHTML = `<span class="todo-mini-day-number">${day}</span>${lunarHtml}`;
        el.onclick = () => {
            todoSelectedDate = date;
            todoCurrentDate = new Date(date);
            todoRenderAll();
        };
        fragment.appendChild(el);
    }
    // 下个月填充
    const totalCells = startPadding + daysInMonth;
    const remaining = (7 - (totalCells % 7)) % 7;
    for (let day = 1; day <= remaining; day++) {
        const el = document.createElement('div');
        el.className = 'todo-mini-day todo-other-month';
        el.textContent = day;
        fragment.appendChild(el);
    }
    grid.appendChild(fragment);
}

function todoHasEvent(date) {
    // 轻量检查：先查普通事件，再查 cron 事件，命中即短路（排除稍后提醒临时事件）
    const hasNormal = todoEvents.some(todoE => !_isSnoozeReminderEvent(todoE) && !todoE.cron && todoIsSameDay(todoE.start, date));
    if (hasNormal) return true;
    // cron 事件使用缓存的解析字段快速判断，避免重复调用 _expandCronEventsForDate
    return todoEvents.some(todoE => {
        if (_isSnoozeReminderEvent(todoE) || !todoE.cron) return false;
        // 尝试用已缓存的 cronParsed 做快速日月匹配
        const p = todoE._cronParsed;
        if (p) {
            const m = date.getMonth() + 1;
            const d = date.getDate();
            const w = date.getDay();
            if (!p.allMon && !p._months.has(m)) return false;
            if (!p.allDay && !p._days.has(d)) return false;
            if (!p.allDow && !p._dows.has(w) && !(w === 0 && p._dows.has(7))) return false;
            return true; // 日月星期都匹配 → 有事件
        }
        // 无缓存时回退到展开方式
        const expanded = _expandCronEventsForDate(todoE, date);
        return expanded.length > 0;
    });
}

// 渲染月视图（使用文档片段优化，动态计算行数）
function todoRenderMonthView() {
    const year = todoCurrentDate.getFullYear();
    const month = todoCurrentDate.getMonth();
    const firstDay = new Date(year, month, 1);
    const lastDay = new Date(year, month + 1, 0);
    const startPadding = _monOffset(firstDay);
    const daysInMonth = lastDay.getDate();
    const grid = todo$('todo-monthGrid');
    if (!grid) return;
    grid.innerHTML = '';
    const fragment = document.createDocumentFragment();
    const prevMonthDays = new Date(year, month, 0).getDate();
    const today = new Date();
    // 上个月填充
    for (let i = startPadding - 1; i >= 0; i--) {
        const el = document.createElement('div');
        el.className = 'todo-month-day todo-other-month';
        el.innerHTML = `<span class="todo-day-number">${prevMonthDays - i}</span>`;
        fragment.appendChild(el);
    }
    // 本月天数
    for (let day = 1; day <= daysInMonth; day++) {
        const date = new Date(year, month, day);
        const el = document.createElement('div');
        el.className = 'todo-month-day';
        // 农历/节假日
        const lunarInfo = _getDayLunarInfo(year, month + 1, day);
        const lunarLabel = _formatLunarLabel(lunarInfo);
        const holidayName = _getHolidayName(lunarInfo);
        const isRest = _isRestDay(lunarInfo);
        const isWorkday = lunarInfo.holiday && lunarInfo.holiday.holiday === false;
        const dow = date.getDay();
        const isWeekend = (dow === 0 || dow === 6);
        // 决定显示标签：节日名（仅非周末法定假日）或其他用农历
        const displayLabel = (holidayName && !isWeekend) ? holidayName : lunarLabel;
        const showHolidayName = displayLabel === holidayName;
        // ✅ 休息日（法定假日/周末）→ 淡蓝色背景
        if (isRest) el.classList.add('todo-rest-day');
        // ✅ 周末
        if (isWeekend) el.classList.add('todo-weekend');
        // ✅ 调休上班日 → 橙色（班）标记
        if (isWorkday) el.classList.add('todo-work-day');
        if (todoIsSameDay(date, today)) el.classList.add('todo-today');
        // 构建标签
        let suffixHtml = '';
        if (displayLabel) {
            // 休息日且未显示节日名时→(休)；调休上班日→(班)；节日名直接显示不加后缀
            if (isRest && !showHolidayName) {
                suffixHtml = `<span class="todo-lunar-label"><span>${displayLabel}</span><span class="todo-rest-tag">休</span></span>`;
            } else if (isWorkday) {
                suffixHtml = `<span class="todo-lunar-label"><span>${displayLabel}</span><span class="todo-work-tag">班</span></span>`;
            } else if (showHolidayName) {
                suffixHtml = `<span class="todo-lunar-label">${displayLabel}</span>`;
            } else {
                suffixHtml = `<span class="todo-lunar-label">${displayLabel}</span>`;
            }
        }
        let html = `<span class="todo-day-number">${day}</span>${suffixHtml}<div class="todo-month-div">`;
        const dayEvents = getEventsForDate(date);
        dayEvents.forEach(todoE => {
            const isCronVirtual = todoE._isCronVirtual;
            const isReminder = todoE.event_type === 'reminder';
            const isAgentTask = !!todoE._isAgentTask || todoE.event_type === 'agent_task';
            const eventTime = isCronVirtual ? todoFormatTime(todoE._cronTime) : '';
            const cronClass = isCronVirtual ? ' todo-cron-event' : '';
            const reminderClass = isReminder ? ' todo-reminder-event' : '';
            const agentClass = isAgentTask ? ' todo-agent-task' : '';
            const onclick = ` onclick="event.stopPropagation(); todoEditEvent('${todoE.id}')"`;
            html += `<div class="todo-month-event todo-${todoE.color || 'blue'}${cronClass}${reminderClass}${agentClass}"${_todoHoverAttrs(todoE)}${onclick}>${isAgentTask ? '🤖 ' : ''}${isCronVirtual ? eventTime + ' ' : ''}${escapeHtml(todoE.title)}</div>`;
        });
        html += `</div><div class="todo-add-event-hint">+</div>`;
        el.innerHTML = html;
        el.onclick = () => todoOpenModal(date);
        fragment.appendChild(el);
    }
    // 下个月填充
    const totalCells = startPadding + daysInMonth;
    const remaining = (7 - (totalCells % 7)) % 7;
    for (let day = 1; day <= remaining; day++) {
        const el = document.createElement('div');
        el.className = 'todo-month-day todo-other-month';
        el.innerHTML = `<span class="todo-day-number">${day}</span>`;
        fragment.appendChild(el);
    }
    grid.appendChild(fragment);
    // 动态计算实际需要的行数并设置 grid-template-rows
    const totalSlots = startPadding + daysInMonth + remaining;
    const actualRows = totalSlots / 7;
    grid.style.gridTemplateRows = `repeat(${actualRows}, 1fr)`;
}

/** 创建24小时时间列（周/日视图共用） */
function todoRenderTimeColumn(container) {
    if (!container) return;
    const fragment = document.createDocumentFragment();
    for (let h = 0; h < 24; h++) {
        const timeSlot = document.createElement('div');
        timeSlot.className = 'todo-time-slot';
        const timeLabel = document.createElement('div');
        timeLabel.className = 'todo-time-label';
        timeLabel.textContent = `${h}:00`;
        timeSlot.appendChild(timeLabel);
        fragment.appendChild(timeSlot);
    }
    container.appendChild(fragment);
}

/** 创建单个日期列的24小时时间槽 */
function todoCreateDayColumnSlots(container) {
    if (!container) return;
    const fragment = document.createDocumentFragment();
    for (let h = 0; h < 24; h++) {
        const slot = document.createElement('div');
        slot.className = 'todo-time-slot';
        fragment.appendChild(slot);
    }
    container.appendChild(fragment);
}

const TODO_WEEKDAY_NAMES = ['周一', '周二', '周三', '周四', '周五', '周六', '周日'];

// 渲染周视图
function todoRenderWeekView() {
    const startOfWeek = new Date(todoCurrentDate);
    // 周一为一周开始
    startOfWeek.setDate(todoCurrentDate.getDate() - ((todoCurrentDate.getDay() + 6) % 7));
    const header = todo$('todo-weekHeader');
    const timeColumn = todo$('todo-weekTimeColumn');
    const columns = todo$('todo-weekColumns');
    if (!header || !timeColumn || !columns) return;
    header.innerHTML = '<div class="todo-time-column"></div>';
    columns.innerHTML = '';
    timeColumn.innerHTML = '';
    todoRenderTimeColumn(timeColumn);
    const _todayForWeek = new Date();
    for (let i = 0; i < 7; i++) {
        const date = new Date(startOfWeek);
        date.setDate(startOfWeek.getDate() + i);
        const isToday = todoIsSameDay(date, _todayForWeek);
        const headerCol = document.createElement('div');
        headerCol.className = 'todo-day-column-header';
        headerCol.innerHTML = `
                    <div class="todo-day-name">${TODO_WEEKDAY_NAMES[i]}</div>
                    <div class="todo-day-number-header ${isToday ? 'todo-today' : ''}">${date.getDate()}</div>
                `;
        header.appendChild(headerCol);
        const col = document.createElement('div');
        col.className = 'todo-day-column';
        todoCreateDayColumnSlots(col);
        // 渲染事件（含重叠自动侧边布局）
        const dayEvents = getEventsForDate(date);
        _layoutOverlappingEvents(dayEvents).forEach(todoE => {
            col.appendChild(todoCreateWeekEvent(todoE, dayEvents));
        });
        col.onclick = (todoEv) => {
            if (todoEv.target === col || todoEv.target.classList.contains('todo-time-slot')) {
                const rect = col.getBoundingClientRect();
                const y = todoEv.clientY - rect.top + col.scrollTop;
                const hour = Math.floor(y / 60);
                const clickedDate = new Date(date);
                clickedDate.setHours(hour, 0, 0, 0);
                todoOpenModal(clickedDate);
            }
        };
        columns.appendChild(col);
    }
}

// 渲染日视图
function todoRenderDayView() {
    const header = todo$('todo-dayViewHeader');
    const timeColumn = todo$('todo-dayTimeColumn');
    const slots = todo$('todo-dayTimeSlots');
    if (!header || !timeColumn || !slots) return;
    const isToday = todoIsSameDay(todoCurrentDate, new Date());
    header.innerHTML = `
                <div class="todo-day-column-header">
                    <div class="todo-day-name">${TODO_WEEKDAY_NAMES[(todoCurrentDate.getDay() + 6) % 7]}</div>
                    <div class="todo-day-number-header ${isToday ? 'todo-today' : ''}">${todoCurrentDate.getDate()}</div>
                </div>
            `;
    timeColumn.innerHTML = '';
    slots.innerHTML = '';
    todoRenderTimeColumn(timeColumn);
    todoCreateDayColumnSlots(slots);
    // 渲染事件（含重叠自动侧边布局）
    const dayEvents = getEventsForDate(todoCurrentDate);
    _layoutOverlappingEvents(dayEvents).forEach(todoE => {
        slots.appendChild(todoCreateWeekEvent(todoE, dayEvents));
    });
    slots.onclick = (todoEv) => {
        if (todoEv.target === slots || todoEv.target.classList.contains('todo-time-slot')) {
            const rect = slots.getBoundingClientRect();
            const y = todoEv.clientY - rect.top + slots.scrollTop;
            const hour = Math.floor(y / 60);
            const clickedDate = new Date(todoCurrentDate);
            clickedDate.setHours(hour, 0, 0, 0);
            todoOpenModal(clickedDate);
        }
    };
}
/**
 * 重叠事件侧边布局算法
 * 将同时段的事件水平分割，为每个事件分配 left/width，避免相互遮挡
 * @param {Array} events - 某一天已排序的事件列表
 * @returns {Array} 添加了 _layoutLeft, _layoutWidth, _layoutTotal 的 events
 */
function _layoutOverlappingEvents(events) {
    if (!events.length) return events;
    // 为每个事件计算时间区间（分钟）
    const periods = events.map(todoE => {
        const isCronVirtual = todoE._isCronVirtual;
        const start = isCronVirtual ? todoE._cronTime : todoE.start;
        const end = isCronVirtual ? new Date(start.getTime() + 30 * 60 * 1000) : todoE.end;
        const startMin = start.getHours() * 60 + start.getMinutes();
        let endMin = end.getHours() * 60 + end.getMinutes();
        // 整天事件（00:00-00:00）视为 0-1440
        if (endMin === 0 && end > start) endMin = 1440;
        return { startMin, endMin, event: todoE };
    });
    // 检测重叠并分组
    const groups = [];
    for (const p of periods) {
        let placed = false;
        for (const group of groups) {
            // 检查与组内任意事件是否有重叠
            const overlaps = group.some(gp => p.startMin < gp.endMin && p.endMin > gp.startMin);
            if (overlaps) {
                group.push(p);
                placed = true;
                break;
            }
        }
        if (!placed) {
            groups.push([p]);
        }
    }
    // 为每个组内的事件分配水平位置
    for (const group of groups) {
        if (group.length === 1) {
            group[0].event._layoutLeft = 0;
            group[0].event._layoutWidth = 1;
            group[0].event._layoutTotal = 1;
        } else {
            const count = group.length;
            // 同一组内再按 startMin 排序，依次分配列
            group.sort((a, b) => a.startMin - b.startMin || b.endMin - a.endMin);
            const colWidth = 1 / count;
            group.forEach((p, idx) => {
                p.event._layoutLeft = idx * colWidth;
                p.event._layoutWidth = colWidth;
                p.event._layoutTotal = count;
            });
        }
    }
    return events;
}
// 创建周事件元素
function todoCreateWeekEvent(todoE, allDayEvents) {
    const isCronVirtual = todoE._isCronVirtual;
    const eventTime = isCronVirtual ? todoE._cronTime : todoE.start;
    const eventEnd = isCronVirtual ? new Date(eventTime.getTime() + 30 * 60 * 1000) : todoE.end;
    const startHour = eventTime.getHours() + eventTime.getMinutes() / 60;
    const duration = (eventEnd - eventTime) / (1000 * 60 * 60);
    const el = document.createElement('div');
    const isReminder = todoE.event_type === 'reminder';
    const isAgentTask = !!todoE._isAgentTask || todoE.event_type === 'agent_task';
    el.className = `todo-week-event todo-${todoE.color}${isCronVirtual ? ' todo-cron-event' : ''}${isReminder ? ' todo-reminder-event' : ''}${isAgentTask ? ' todo-agent-task' : ''}`;
    // 悬浮详情面板：用 data-* 关联事件（cron 虚拟实例额外记本次实例时间）
    el.dataset.eventId = todoE.id;
    if (isCronVirtual && todoE._cronTime instanceof Date) {
        el.dataset.cronTime = String(todoE._cronTime.getTime());
    }
    el.style.top = `${startHour * 60}px`;
    el.style.height = `${Math.max(duration * 60, 20)}px`;
    // 重叠布局 - 并排显示时左右各留 4px 间隙
    if (todoE._layoutWidth !== undefined && todoE._layoutWidth < 1) {
        const gapPx = 4;
        const colIdx = Math.round(todoE._layoutLeft / todoE._layoutWidth);
        const colCount = todoE._layoutTotal;
        el.style.right = 'auto';
        el.style.left = `${todoE._layoutLeft * 100}%`;
        el.style.width = `${todoE._layoutWidth * 100}%`;
        // 用透明 border 做间隙，background-clip 让背景色不进入 border 区域
        el.style.boxSizing = 'border-box';
        el.style.backgroundClip = 'padding-box';
        el.style.borderLeft = `${gapPx / 2}px solid transparent`;
        el.style.borderRight = `${gapPx / 2}px solid transparent`;
        el.style.zIndex = colCount - colIdx;
    }
    if (isCronVirtual) {
        el.innerHTML = `
                    <div style="font-size:10px;opacity:0.8;">${isAgentTask ? '🤖 定时 Agent' : '🔄'} ${todoFormatTime(eventTime)}</div>
                    <div style="font-size:11px;">${escapeHtml(todoE.title)}</div>
                `;
        // 不再设置原生 title：悬浮已有详情面板，原生 tooltip 会与其重叠
        el.style.cursor = 'pointer';
        el.onclick = (todoEv) => {
            todoEv.stopPropagation();
            todoEditEvent(todoE.id);
        };
    } else if (isReminder) {
        // 单点提醒：时间胶囊（最小高度），点击打开提醒编辑
        el.innerHTML = `
                    <div class="todo-event-time-small">🔔 ${todoFormatTime(eventTime)}</div>
                    <div>${escapeHtml(todoE.title)}</div>
                `;
        el.style.cursor = 'pointer';
        el.onclick = (todoEv) => {
            todoEv.stopPropagation();
            todoEditEvent(todoE.id);
        };
    } else {
        el.innerHTML = `
                    <div class="todo-event-time-small">${todoFormatTime(todoE.start)} - ${todoFormatTime(todoE.end)}</div>
                    <div>${escapeHtml(todoE.title)}</div>
                `;
        el.draggable = true;
        el.ondragstart = (todoEv) => {
            todoEv.dataTransfer.setData('eventId', todoE.id);
            el.classList.add('todo-dragging');
        };
        el.ondragend = () => el.classList.remove('todo-dragging');
        el.onclick = (todoEv) => {
            todoEv.stopPropagation();
            todoEditEvent(todoE.id);
        };
    }
    return el;
}

// 渲染今日事件侧边栏
let _todoScheduleTab = 'today'; // today / history
let _todoHistorySource = 'schedule'; // schedule / agent
// 切换日程标签
function todoSwitchScheduleTab(tab) {
    _todoScheduleTab = tab;
    document.querySelectorAll('.todo-schedule-tab').forEach(function (t) {
        t.classList.toggle('todo-schedule-tab-active', t.dataset.tab === tab);
    });
    document.getElementById('todo-todayEvents').style.display = tab === 'today' ? '' : 'none';
    document.getElementById('todo-historyEvents').style.display = tab === 'history' ? '' : 'none';
    if (tab === 'today') todoRenderTodayEvents();
    else todoRenderHistoryEvents();
}
// 渲染今日事件
function todoRenderTodayEvents() {
    const container = todo$('todo-todayEvents');
    if (!container) return;
    const today = new Date();
    const now = Date.now();
    const todayEvents = getEventsForDate(today);
    // 过滤：仅显示当前时间之后的日程
    const upcoming = [];
    todayEvents.forEach(function (todoE) {
        const raw = todoE._isCronVirtual ? todoE._cronTime : todoE.start;
        const eventTime = raw instanceof Date ? raw : new Date(raw);
        if (!isNaN(eventTime) && eventTime >= now) {
            upcoming.push(todoE);
        }
    });
    // 更新数量（写在按钮文本内）
    const countEl = todo$('todo-todayCount');
    if (upcoming.length === 0) {
        container.innerHTML = '<div class="todo-empty-state">今日暂无待办日程</div>';
        return;
    }
    let html = '';
    for (let i = 0; i < upcoming.length; i++) {
        const todoE = upcoming[i];
        const isCronVirtual = todoE._isCronVirtual;
        const isAgentTask = !!todoE._isAgentTask || todoE.event_type === 'agent_task';
        const eventTime = isCronVirtual ? todoFormatTime(todoE._cronTime) : (todoE.start instanceof Date ? todoE.start : new Date(todoE.start));
        const endDate = isCronVirtual ? null : (todoE.end instanceof Date ? todoE.end : new Date(todoE.end));
        let timeStr;
        if (isCronVirtual) {
            timeStr = (isAgentTask ? '🤖 ' : '🔄 ') + eventTime;
        } else if (eventTime instanceof Date && !isNaN(eventTime) && endDate instanceof Date && !isNaN(endDate)) {
            timeStr = todoFormatTime(eventTime) + ' - ' + todoFormatTime(endDate);
        } else {
            timeStr = '';
        }
        const cronClass = isCronVirtual ? ' todo-cron-sidebar' : '';
        const agentClass = isAgentTask ? ' todo-agent-task' : '';
        html += '<div class="todo-event-item todo-' + (todoE.color || 'blue') + cronClass + agentClass + '"' + _todoHoverAttrs(todoE) + ' onclick="todoEditEvent(\'' + todoE.id + '\')">' +
            '<div class="todo-event-time">' + timeStr + '</div>' +
            '<div class="todo-event-title">' + escapeHtml(todoE.title) + '</div>' +
            '</div>';
    }
    container.innerHTML = html;
    if (countEl) countEl.innerText = upcoming.length;
}

function todoRenderHistoryEvents() {
    const list = todo$('todo-historyList');
    if (!list) return;
    const startStr = todo$('todo-historyStart').value;
    const endStr = todo$('todo-historyEnd').value;
    const searchKeyword = todo$('todo-historySearch').value.trim().toLowerCase();

    const startFilter = startStr ? new Date(startStr + 'T00:00:00') : null;
    const endFilter = endStr ? new Date(endStr + 'T23:59:59') : null;
    _todoSyncHistorySourceTabs();
    const countEl = todo$('todo-historyCount');

    // 历史按来源切换：日程 / 定时 Agent（D8＝A）。默认仍显示日程。
    if (_todoHistorySource === 'agent') {
        const agentRuns = _todoFilterAgentRuns(startFilter, endFilter, searchKeyword);
        if (countEl) countEl.textContent = agentRuns.length;
        if (!agentRuns.length) {
            list.innerHTML = '<div class="todo-empty-state">暂无定时 Agent 历史</div>';
            return;
        }
        list.innerHTML = _todoRenderAgentRunsHistory(agentRuns);
        return;
    }

    const now = Date.now();
    const historyMap = new Map();
    todoEvents.forEach(function (todoE) {
        if (_isSnoozeReminderEvent(todoE)) return; // 稍后提醒临时事件不显示在历史中
        if (todoE._isAgentTask) return; // 定时 Agent 由运行记录单独展示
        if (todoE.cron) {
            const cronStart = todoE.start instanceof Date ? todoE.start : new Date(todoE.start);
            const cronEnd = todoE.end instanceof Date ? todoE.end : new Date(todoE.end);
            const cursor = new Date(cronStart);
            cursor.setHours(0, 0, 0, 0);
            const scanEnd = new Date(Math.min(cronEnd.getTime(), now));
            // 安全上限：最多扫描 365 天，防止跨多年的 cron 事件导致卡死
            const MAX_SCAN_DAYS = 365;
            let daysScanned = 0;
            while (cursor <= scanEnd && daysScanned < MAX_SCAN_DAYS) {
                const expanded = _expandCronEventsForDate(todoE, cursor);
                expanded.forEach(function (ev) {
                    const et = ev._cronTime.getTime();
                    if (et < now) {
                        if (searchKeyword && !ev.title.toLowerCase().includes(searchKeyword)) return;
                        if ((!startFilter || et >= startFilter.getTime()) && (!endFilter || et <= endFilter.getTime())) {
                            historyMap.set(ev._cronTime.getTime() + '-' + ev.id, ev);
                        }
                    }
                });
                cursor.setDate(cursor.getDate() + 1);
                daysScanned++;
            }
        } else {
            const et = todoE.start instanceof Date ? todoE.start.getTime() : new Date(todoE.start).getTime();
            if (et < now) {
                if (searchKeyword && !todoE.title.toLowerCase().includes(searchKeyword)) return;
                if ((!startFilter || et >= startFilter.getTime()) && (!endFilter || et <= endFilter.getTime())) {
                    historyMap.set(et + '-' + todoE.id, todoE);
                }
            }
        }
    });
    // 排序历史事件
    const sorted = Array.from(historyMap.values()).sort(function (a, b) {
        const aT = a._cronTime || a.start;
        const bT = b._cronTime || b.start;
        return bT - aT; // 倒序，最新的在前
    });
    if (countEl) countEl.textContent = sorted.length;

    if (sorted.length === 0) {
        list.innerHTML = '<div class="todo-empty-state">暂无历史日程</div>';
        return;
    }
    // 渲染历史事件（普通日程）
    let html = sorted.map(function (todoE) {
        const isCronVirtual = todoE._isCronVirtual;
        const eventTime = isCronVirtual ? todoE._cronTime : (todoE.start instanceof Date ? todoE.start : new Date(todoE.start));
        const endDate = isCronVirtual ? null : (todoE.end instanceof Date ? todoE.end : new Date(todoE.end));
        const dateStr = eventTime instanceof Date ? eventTime.toLocaleString('zh-CN', {
            month: '2-digit',
            day: '2-digit',
            hour: '2-digit',
            minute: '2-digit'
        }) : '';
        const timeStr = isCronVirtual
            ? '\uD83D\uDD04 ' + dateStr
            : (endDate
                ? dateStr + ' - ' + (endDate instanceof Date ? endDate.toLocaleString('zh-CN', {
                    hour: '2-digit',
                    minute: '2-digit'
                }) : '')
                : dateStr);
        const cronClass = isCronVirtual ? ' todo-cron-sidebar' : '';
        return '<div class="todo-event-item todo-' + (todoE.color || 'blue') + cronClass + '"' + _todoHoverAttrs(todoE) + ' onclick="todoEditEvent(\'' + todoE.id + '\')">' +
            '<div class="todo-event-time">' + timeStr + '</div>' +
            '<div class="todo-event-title">' + escapeHtml(todoE.title) + '</div>' +
            '</div>';
    }).join('');
    list.innerHTML = html;
}

function _todoSyncHistorySourceTabs() {
    document.querySelectorAll('#todo-historySourceTabs .todo-history-source-tab').forEach((btn) => {
        btn.classList.toggle('todo-history-source-tab-active', btn.dataset.historySource === _todoHistorySource);
    });
}

function todoSwitchHistorySource(source) {
    _todoHistorySource = source === 'agent' ? 'agent' : 'schedule';
    todoRenderHistoryEvents();
}

function _todoAgentRunTime(run) {
    return run.scheduled_for || run.started_at || run.created_at || 0;
}

function _todoFilterAgentRuns(startFilter, endFilter, keyword) {
    const runs = Array.isArray(_todoAgentRuns) ? _todoAgentRuns : [];
    return runs.filter(function (r) {
        const ts = _todoAgentRunTime(r);
        if (startFilter && ts < startFilter.getTime()) return false;
        if (endFilter && ts > endFilter.getTime()) return false;
        if (keyword) {
            const hay = [r.task_title, r.result_summary, r.error_message, r.result_text].filter(Boolean).join(' ').toLowerCase();
            if (!hay.includes(keyword)) return false;
        }
        return true;
    }).sort(function (a, b) {
        return _todoAgentRunTime(b) - _todoAgentRunTime(a);
    });
}

function _todoRenderAgentRunsHistory(runs) {
    const labels = { queued: '排队中', running: '运行中', success: '成功', failed: '失败', cancelled: '已取消', missed: '错过', interrupted: '已中断' };
    return runs.map(function (r) {
            const ts = _todoAgentRunTime(r);
            const time = ts ? new Date(ts).toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' }) : '';
            const summary = r.result_summary || r.error_message || '';
            const cls = ['success', 'failed', 'interrupted', 'missed', 'cancelled', 'queued', 'running'].includes(r.status) ? r.status : 'idle';
            return '<div class="todo-agent-run-item" data-agent-run-id="' + escapeHtml(String(r.id)) + '" onclick="if (typeof openAgentScheduleRunDetail === \'function\') openAgentScheduleRunDetail(\'' + escapeHtml(String(r.id)) + '\')">' +
                '<div class="todo-agent-run-head">' +
                '<div style="min-width:0"><div class="todo-agent-run-title">' + escapeHtml(r.task_title || '定时任务') + '</div>' +
                '<div class="todo-agent-run-time">' + escapeHtml(time) + ' · ' + escapeHtml(({ schedule: '到点', catch_up: '补跑', manual: '手动', retry: '重试', missed: '错过' })[r.trigger] || r.trigger || '') + '</div></div>' +
                '<span class="as-badge as-badge-' + escapeHtml(cls) + '">' + escapeHtml(labels[r.status] || r.status || '') + '</span></div>' +
                (summary ? '<div class="todo-agent-run-summary">' + escapeHtml(summary) + '</div>' : '') +
                '</div>';
        }).join('');
}
// 当前时间线
function todoRenderCurrentTimeLine() {
    const now = new Date();
    const currentHour = now.getHours() + now.getMinutes() / 60;
    // 清除旧的时间线
    document.querySelectorAll('.todo-current-time-line').forEach(el => el.remove());
    if (todoCurrentView === 'week') {
        // 基于当前真实时间计算所在周（周一为一周开始）
        const realWeekStart = new Date(now);
        realWeekStart.setDate(now.getDate() - ((now.getDay() + 6) % 7));
        realWeekStart.setHours(0, 0, 0, 0);
        const startOfWeek = new Date(todoCurrentDate);
        startOfWeek.setDate(todoCurrentDate.getDate() - ((todoCurrentDate.getDay() + 6) % 7));
        startOfWeek.setHours(0, 0, 0, 0);
        // 只有当当前周与视图周匹配时才显示时间线
        if (realWeekStart.getTime() === startOfWeek.getTime()) {
            const columns = todo$('todo-weekColumns');
            if (columns) {
                const dayDiff = (now.getDay() + 6) % 7; // 周一=0, ..., 周日=6
                if (columns.children[dayDiff]) {
                    const line = document.createElement('div');
                    line.className = 'todo-current-time-line';
                    line.style.top = `${currentHour * 60}px`;
                    columns.children[dayDiff].appendChild(line);
                }
            }
        }
    } else if (todoCurrentView === 'day' && todoIsSameDay(todoCurrentDate, now)) {
        const slots = todo$('todo-dayTimeSlots');
        if (slots) {
            const line = document.createElement('div');
            line.className = 'todo-current-time-line';
            line.style.top = `${currentHour * 60}px`;
            slots.appendChild(line);
        }
    }
}
// 工具函数
function todoIsSameDay(d1, d2) {
    return d1.getFullYear() === d2.getFullYear() &&
        d1.getMonth() === d2.getMonth() &&
        d1.getDate() === d2.getDate();
}
// 格式化时间
function todoFormatTime(date) {
    return `${String(date.getHours()).padStart(2, '0')}:${String(date.getMinutes()).padStart(2, '0')}`;
}
// 格式化日期时间（本地时间）   
function todoFormatDateTimeLocal(date) {
    const year = date.getFullYear();
    const month = String(date.getMonth() + 1).padStart(2, '0');
    const day = String(date.getDate()).padStart(2, '0');
    const hours = String(date.getHours()).padStart(2, '0');
    const minutes = String(date.getMinutes()).padStart(2, '0');
    return `${year}-${month}-${day}T${hours}:${minutes}`;
}
// 视图切换
function todoSwitchView(view, todoEv) {
    // 甘特图打开时：月/周/日改为切换甘特图刻度（不退出甘特图）
    if (typeof _todoGanttOpen !== 'undefined' && _todoGanttOpen) {
        _todoGanttSetScale(view);
        return;
    }
    todoCurrentView = view;
    document.querySelectorAll('.todo-view-btn').forEach(btn => btn.classList.remove('todo-active'));
    if (todoEv && todoEv.target) todoEv.target.classList.add('todo-active');
    const monthView = todo$('todo-monthView');
    const weekView = todo$('todo-weekView');
    const dayView = todo$('todo-dayView');
    if (monthView) monthView.style.display = view === 'month' ? 'flex' : 'none';
    if (weekView) weekView.style.display = view === 'week' ? 'flex' : 'none';
    if (dayView) dayView.style.display = view === 'day' ? 'flex' : 'none';
    todoRenderAll();
}
// 日期导航
function todoChangeDate(delta) {
    // 甘特图：前后翻页 = 时间轴横向翻页（两种视图下都生效）
    if (typeof _todoGanttOpen !== 'undefined' && _todoGanttOpen) {
        todoGanttShift(delta);
        return;
    }
    if (todoCurrentView === 'month') {
        const newMonth = todoCurrentDate.getMonth() + delta;
        const dd = new Date(todoCurrentDate);
        dd.setDate(1);
        dd.setMonth(newMonth);
        todoCurrentDate = dd;
    } else if (todoCurrentView === 'week') {
        todoCurrentDate.setDate(todoCurrentDate.getDate() + delta * 7);
    } else {
        todoCurrentDate.setDate(todoCurrentDate.getDate() + delta);
    }
    todoRenderAll();
    // 异步加载切换后年份的节假日数据
    _refreshHolidayYear(todoCurrentDate.getFullYear());
}
// 迷你日历月份切换
function todoChangeMiniMonth(delta) {
    const newMonth = todoMiniCalendarDate.getMonth() + delta;
    todoMiniCalendarDate.setDate(1); // 先设为1号避免跨月溢出
    todoMiniCalendarDate.setMonth(newMonth);
    // 同步主日历到迷你日历选中的月份
    todoCurrentDate = new Date(todoMiniCalendarDate);
    todoRenderAll();
    _refreshHolidayYear(todoCurrentDate.getFullYear());
}
// 跳转到今天
function todoGoToToday() {
    // 甘特图：滚动到今日线（两种视图下都生效）
    if (typeof _todoGanttOpen !== 'undefined' && _todoGanttOpen) {
        todoGanttGoToday();
        return;
    }
    todoCurrentDate = new Date();
    todoSelectedDate = new Date();
    todoMiniCalendarDate = new Date();
    todoRenderAll();
    _refreshHolidayYear(todoCurrentDate.getFullYear());
}
function todoUpdateDay(el) {
    const now = new Date();
    const year = now.getFullYear();
    const month = now.getMonth() + 1;
    const day = now.getDate();
    const weekDays = ['日', '一', '二', '三', '四', '五', '六'];
    const weekDay = weekDays[now.getDay()];
    el.textContent = `${year}年${month}月${day}日 周${weekDay}`;
}
// 实时时间更新
function todoUpdateModalTime(el) {
    const now = new Date();
    const year = now.getFullYear();
    const month = now.getMonth() + 1;
    const day = now.getDate();
    const hours = String(now.getHours()).padStart(2, '0');
    const minutes = String(now.getMinutes()).padStart(2, '0');
    const seconds = String(now.getSeconds()).padStart(2, '0');
    const weekDays = ['日', '一', '二', '三', '四', '五', '六'];
    const weekDay = weekDays[now.getDay()];
    el.textContent = `${year}年${month}月${day}日 周${weekDay} ${hours}:${minutes}:${seconds}`;
}
//解析 cron 表达式为中文说明
function todoParseCron(cronExpr) {
    if (!cronExpr || !cronExpr.trim()) return '';
    if (typeof cronstrue === 'undefined') return cronExpr;
    try {
        return cronstrue.toString(cronExpr, { locale: 'zh_CN', use24HourTimeFormat: true });
    } catch (e) {
        try {
            return cronstrue.toString(cronExpr, { use24HourTimeFormat: true });
        } catch (e2) {
            return '⚠️ 无效的 Cron 表达式';
        }
    }
}
//更新 cron 预览
function todoUpdateCronPreview() {
    const input = todo$('todo-eventCron');
    const preview = todo$('todo-cron-preview');
    if (!input || !preview) return;
    const val = input.value.trim();
    if (!val) {
        preview.textContent = '';
        return;
    }
    preview.textContent = '📋 ' + todoParseCron(val);
}
// 绑定预设按钮事件
function todoBindCronPresets() {
    const presets = document.querySelectorAll('.todo-cron-btn');
    presets.forEach(btn => {
        btn.onclick = (e) => {
            e.stopPropagation();
            const input = todo$('todo-eventCron');
            if (!input) return;
            input.value = btn.dataset.cron;
            todoUpdateCronPreview();
        };
    });
    // 输入框实时解析
    const input = todo$('todo-eventCron');
    if (input) {
        input.oninput = todoUpdateCronPreview;
    }
}
// 弹窗操作
function todoOpenModal(date = null) {
    todoEditingEvent = null;
    const titleEl = todo$('todo-modalTitle');
    const deleteBtn = todo$('todo-deleteBtn');
    const eventTitle = todo$('todo-eventTitle');
    const eventDesc = todo$('todo-eventDesc');
    const eventStart = todo$('todo-eventStart');
    const eventEnd = todo$('todo-eventEnd');
    const modal = todo$('todo-modal');
    const timeDisplay = todo$('todo-modalTitle-time');
    const cronInput = todo$('todo-eventCron');
    if (!modal || !titleEl || !deleteBtn || !eventTitle || !eventDesc || !eventStart || !eventEnd) return;
    titleEl.textContent = '新建日程';
    deleteBtn.style.display = 'none';
    eventTitle.value = '';
    eventDesc.value = '';
    if (cronInput) cronInput.value = '';
    todoUpdateCronPreview();
    // 新建日程：日期跟随点击/默认今天，时分始终为当前时间（用户要求），结束默认当天 23:59:59
    const now = new Date();
    const start = date ? new Date(date) : new Date();
    start.setHours(now.getHours(), now.getMinutes(), 0, 0);
    const end = new Date(start);
    end.setHours(23, 59, 59, 999);
    eventStart.value = todoFormatDateTimeLocal(start);
    eventEnd.value = todoFormatDateTimeLocal(end);
    // 弹窗实时时间显示
    if (timeDisplay) {
        todoUpdateModalTime(timeDisplay);
        // 每秒更新时间
        TimerManager.set('todoModalTime', () => todoUpdateModalTime(timeDisplay), 1000);
    }
    const defaultColor = document.querySelector('.todo-color-option[data-color="orange"]');
    if (defaultColor) todoSelectColor(defaultColor);
    // 新建日程：提醒默认开启、提前 0 分钟
    const notifyCb = todo$('todo-eventNotify');
    if (notifyCb) notifyCb.checked = true;
    const notifyBefore = todo$('todo-eventNotifyBefore');
    if (notifyBefore) notifyBefore.value = '0';
    modal.classList.add('todo-active');
}
// 编辑事件
function todoEditEvent(id) {
    const todoE = todoEvents.find(todoEv => todoEv.id === id);
    if (!todoE) return;
    if (todoE._isAgentTask || todoE.event_type === 'agent_task') {
        if (typeof openAgentScheduleTaskModal === 'function') {
            openAgentScheduleTaskModal(todoE._agentTaskId || String(id).replace(/^agent:/, ''));
        }
        return;
    }
    // 提醒（闹钟式单点事件）走独立提醒模态框
    if (todoE.event_type === 'reminder') {
        todoOpenReminderModal(todoE);
        return;
    }
    const titleEl = todo$('todo-modalTitle');
    const deleteBtn = todo$('todo-deleteBtn');
    const eventTitle = todo$('todo-eventTitle');
    const eventDesc = todo$('todo-eventDesc');
    const eventStart = todo$('todo-eventStart');
    const eventEnd = todo$('todo-eventEnd');
    const modal = todo$('todo-modal');
    const timeDisplay = todo$('todo-modalTitle-time');
    const cronInput = todo$('todo-eventCron');
    if (!modal || !titleEl || !deleteBtn || !eventTitle || !eventDesc || !eventStart || !eventEnd) return;
    todoEditingEvent = todoE;
    titleEl.textContent = '编辑日程';
    deleteBtn.style.display = 'block';
    eventTitle.value = todoE.title;
    eventDesc.value = todoE.desc || '';
    eventStart.value = todoFormatDateTimeLocal(todoE.start);
    eventEnd.value = todoFormatDateTimeLocal(todoE.end);
    // cron 表达式
    if (cronInput) {
        cronInput.value = todoE.cron || '';
        todoUpdateCronPreview();
    }
    // 弹窗实时时间显示
    if (timeDisplay) {
        todoUpdateModalTime(timeDisplay);
        TimerManager.set('todoModalTime', () => todoUpdateModalTime(timeDisplay), 1000);
    }
    const colorEl = document.querySelector(`.todo-color-option[data-color="${todoE.color}"]`);
    if (colorEl) todoSelectColor(colorEl);
    // 编辑日程：回填提醒开关与提前量
    const notifyCb = todo$('todo-eventNotify');
    if (notifyCb) notifyCb.checked = todoE.notify !== false;
    const notifyBefore = todo$('todo-eventNotifyBefore');
    if (notifyBefore) notifyBefore.value = todoE.notify_before || 0;
    modal.classList.add('todo-active');
}
// 关闭弹窗
function todoCloseModal() {
    const modal = todo$('todo-modal');
    if (modal) modal.classList.remove('todo-active');
    todoEditingEvent = null;
    // 关闭弹窗时清除实时时间定时器
    TimerManager.clear('todoModalTime');
}
// 选择颜色
function todoSelectColor(el) {
    if (!el) return;
    document.querySelectorAll('#todo-modal .todo-color-option').forEach(c => c.classList.remove('todo-selected'));
    el.classList.add('todo-selected');
    todoSelectedColor = el.dataset.color;
}
// ── 独立提醒（闹钟式：标题/时间/颜色/备注；内部为 event_type=reminder 单点事件）──
let todoReminderEditing = null;
let todoReminderSelectedColor = 'blue';

function todoReminderSelectColor(el) {
    if (!el) return;
    document.querySelectorAll('#todo-reminderModal .todo-color-option').forEach(c => c.classList.remove('todo-selected'));
    el.classList.add('todo-selected');
    todoReminderSelectedColor = el.dataset.color;
}

function todoOpenReminderModal(event = null) {
    const modal = todo$('todo-reminderModal');
    const titleEl = todo$('todo-reminderModalTitle');
    const inputTitle = todo$('todo-reminderTitle');
    const inputTime = todo$('todo-reminderTime');
    const inputNote = todo$('todo-reminderNote');
    const deleteBtn = todo$('todo-reminderDeleteBtn');
    if (!modal || !inputTitle || !inputTime || !inputNote) return;
    todoReminderEditing = event;
    const colorEls = document.querySelectorAll('#todo-reminderModal .todo-color-option');
    if (event) {
        titleEl.textContent = '编辑提醒';
        inputTitle.value = event.title || '';
        const t = event.start instanceof Date ? event.start : new Date(event.start);
        inputTime.value = todoFormatDateTimeLocal(t);
        inputNote.value = event.desc || '';
        todoReminderSelectedColor = event.color || 'blue';
        if (deleteBtn) deleteBtn.style.display = '';
    } else {
        titleEl.textContent = '新建提醒';
        inputTitle.value = '';
        const now = new Date();
        // 默认下一个 5 分钟整点
        now.setMinutes(now.getMinutes() + (5 - (now.getMinutes() % 5)) % 5, 0, 0);
        inputTime.value = todoFormatDateTimeLocal(now);
        inputNote.value = '';
        todoReminderSelectedColor = 'blue';
        if (deleteBtn) deleteBtn.style.display = 'none';
    }
    colorEls.forEach(c => c.classList.toggle('todo-selected', c.dataset.color === todoReminderSelectedColor));
    modal.classList.add('todo-active');
}

function todoCloseReminderModal() {
    const modal = todo$('todo-reminderModal');
    if (modal) modal.classList.remove('todo-active');
    todoReminderEditing = null;
}

async function todoSaveReminder() {
    const inputTitle = todo$('todo-reminderTitle');
    const inputTime = todo$('todo-reminderTime');
    const inputNote = todo$('todo-reminderNote');
    if (!inputTitle || !inputTime || !inputNote) return;
    const title = inputTitle.value.trim();
    const timeVal = inputTime.value;
    if (!title) {
        showNotification('请输入提醒标题', 'warning');
        return;
    }
    if (!timeVal) {
        showNotification('请选择提醒时间', 'warning');
        return;
    }
    const t = new Date(timeVal);
    const input = {
        title,
        start: _dateToLocalISO(t),
        end: _dateToLocalISO(t),
        color: todoReminderSelectedColor,
        desc: inputNote.value.trim(),
        event_type: 'reminder',
        notify: true,
    };
    try {
        if (todoReminderEditing) {
            const updated = await ScheduleService.update(currentRootPath, todoReminderEditing.id, input);
            const idx = todoEvents.findIndex(e => e.id === updated.id);
            if (idx >= 0) todoEvents[idx] = { ...updated, start: new Date(updated.start), end: new Date(updated.end) };
        } else {
            const res = await ScheduleService.add(currentRootPath, input);
            todoEvents.push({ ...res.event, start: new Date(res.event.start), end: new Date(res.event.end) });
        }
    } catch (e) {
        showNotification('保存提醒失败: ' + e, 'error');
        return;
    }
    todoCloseReminderModal();
    _invalidateEventsCache();
    todoRenderAll();
    todoUpdateLocalScheduler();
}

async function todoDeleteReminder() {
    if (!todoReminderEditing) return;
    const id = todoReminderEditing.id;
    try {
        await ScheduleService.remove(currentRootPath, id);
        todoEvents = todoEvents.filter(e => e.id !== id);
    } catch (e) {
        showNotification('删除提醒失败: ' + e, 'error');
        return;
    }
    todoCloseReminderModal();
    _invalidateEventsCache();
    todoRenderAll();
    todoUpdateLocalScheduler();
}
async function todoSaveEvent() {
    const eventTitle = todo$('todo-eventTitle');
    const eventDesc = todo$('todo-eventDesc');
    const eventStart = todo$('todo-eventStart');
    const eventEnd = todo$('todo-eventEnd');
    const cronInput = todo$('todo-eventCron');
    if (!eventTitle || !eventDesc || !eventStart || !eventEnd) return;
    const title = eventTitle.value.trim();
    const start = new Date(eventStart.value);
    const end = new Date(eventEnd.value);
    const desc = eventDesc.value.trim();
    const cron = cronInput ? cronInput.value.trim() : '';
    if (!title) {
        showNotification('请输入日程标题', 'warning');
        return;
    }
    // 校验 Cron 表达式（前端即时提示；最终校验由 Rust 引擎执行）
    if (cron && typeof cronstrue !== 'undefined') {
        try {
            cronstrue.toString(cron, { locale: 'zh_CN', use24HourTimeFormat: true });
        } catch (e) {
            try {
                cronstrue.toString(cron, { use24HourTimeFormat: true });
            } catch (e2) {
                showNotification('⚠️ Cron 表达式无效，请检查格式', 'warning');
                return;
            }
        }
    }
    const input = {
        title,
        start: _dateToLocalISO(start),
        end: _dateToLocalISO(end),
        color: todoSelectedColor,
        desc,
        cron,
        notify: (todo$('todo-eventNotify') || {}).checked !== false,
        notify_before: parseInt((todo$('todo-eventNotifyBefore') || {}).value, 10) || 0,
    };
    try {
        if (todoEditingEvent) {
            const updated = await ScheduleService.update(currentRootPath, todoEditingEvent.id, input);
            const idx = todoEvents.findIndex(e => e.id === updated.id);
            if (idx >= 0) todoEvents[idx] = { ...updated, start: new Date(updated.start), end: new Date(updated.end) };
        } else {
            const res = await ScheduleService.add(currentRootPath, input);
            todoEvents.push({ ...res.event, start: new Date(res.event.start), end: new Date(res.event.end) });
            if (res.conflicts && res.conflicts.length > 0) {
                showNotification(`⚠ 与 ${res.conflicts.length} 个现有日程时间冲突`, 'warning');
            }
        }
    } catch (e) {
        showNotification('保存日程失败: ' + e, 'error');
        return;
    }
    todoCloseModal();
    _invalidateEventsCache();
    todoRenderAll();
    todoUpdateLocalScheduler();
}
// 删除当前编辑的事件   
async function todoDeleteEvent() {
    if (!todoEditingEvent) return;
    const deletedId = todoEditingEvent.id;
    const deletedTitle = todoEditingEvent.title;
    try {
        await ScheduleService.remove(currentRootPath, deletedId);
        // 级联清理关联的"稍后提醒"事件：先删后端持久化记录（重启后不残留孤儿提醒），再清内存镜像
        if (deletedTitle) {
            try {
                const all = await ScheduleService.list(currentRootPath);
                const snoozePrefix = `[稍后提醒] ${deletedTitle}`;
                for (const s of all) {
                    if (s.title === snoozePrefix) {
                        await ScheduleService.remove(currentRootPath, s.id);
                    }
                }
            } catch (e) {
                console.warn('清理稍后提醒失败:', e);
            }
        }
        todoEvents = todoEvents.filter(todoE => {
            if (todoE.id === deletedId) return false;
            if (deletedTitle && todoE.title === `[稍后提醒] ${deletedTitle}`) return false;
            return true;
        });
    } catch (e) {
        showNotification('删除日程失败: ' + e, 'error');
        return;
    }
    _invalidateEventsCache();
    todoCloseModal();
    todoRenderAll();
    todoUpdateLocalScheduler();
}
function _dateToLocalISO(d) {
    // 复用 todoFormatDateTimeLocal，增加 Date 类型校验
    return d instanceof Date ? todoFormatDateTimeLocal(d) : d;
}
// 日程数据已由 Rust 引擎（schedule_add/update/remove）持久化到 .mdgo/index_schedule.json；
// 本函数保留调用点（防抖），Tauri 模式下改为从 Rust 刷新内存镜像，不再前端直写文件。
let _syncTimer = null;
async function todoSyncToFile() {
    if (_syncTimer) clearTimeout(_syncTimer);
    _syncTimer = setTimeout(async () => {
        _syncTimer = null;
        try {
            const list = await ScheduleService.list(currentRootPath);
            if (Array.isArray(list)) {
                todoEvents = list.map(e => ({ ...e, start: new Date(e.start), end: new Date(e.end) }));
                _todoApplyAgentTaskProjection();
                _invalidateEventsCache();
                todoRenderAll();
                todoUpdateLocalScheduler();
            }
        } catch (e) {
            console.error('刷新日程失败:', e);
        }
    }, 500);
}
// 从 Rust 引擎加载日程数据（schedule_list 读取 .mdgo/index_schedule.json）
async function todoLoadFromFile() {
    try {
        const list = await ScheduleService.list(currentRootPath);
        if (Array.isArray(list)) {
            todoEvents = list.map(e => ({ ...e, start: new Date(e.start), end: new Date(e.end) }));
        }
    } catch (e) {
        console.error('从 Rust 加载日程失败:', e);
    }
}

/** 定时 Agent 任务 → 日历合成事件。
 *
 * 不写入 schedule_events：每个任务映射为一个“从当前分钟开始的无限期 Cron 日程”，
 * 让月/周/日、今日日程、迷你日历、甘特图、hover 浮层复用现有日程渲染。
 * 点击分派在 todoEditEvent 中转到定时 Agent 编辑器；历史区另行展示真实运行记录。
 */
function _todoAgentStamp(ms) {
    if (!ms) return '';
    const d = new Date(ms);
    if (Number.isNaN(d.getTime())) return '';
    const p = (n) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}T${p(d.getHours())}:${p(d.getMinutes())}`;
}

function _todoApplyAgentTaskProjection() {
    // 先移除上一轮投影（只移标记过的，不影响真实日程）。
    todoEvents = todoEvents.filter(e => !e._isAgentTask);
    const latestByTask = new Map();
    for (const r of (_todoAgentRuns || [])) {
        if (r && r.task_id && !latestByTask.has(r.task_id)) latestByTask.set(r.task_id, r);
    }
    const now = new Date();
    now.setSeconds(0, 0);
    const end = new Date(now.getTime());
    end.setFullYear(2099, 11, 31);
    end.setHours(23, 59, 59, 999);
    for (const task of (_todoAgentTasks || [])) {
        if (!task || !task.enabled || !task.cron) continue;
        todoEvents.push({
            id: `agent:${task.id}`,
            title: task.name,
            start: now,
            end,
            color: 'agent',
            desc: '定时 Agent 任务（无人值守）',
            cron: task.cron,
            notify: false,
            notify_before: 0,
            event_type: 'agent_task',
            priority: '',
            related: { docs: [], tasks: [], git: [] },
            ai: {},
            created_at: _todoAgentStamp(task.created_at),
            updated_at: _todoAgentStamp(task.updated_at),
            _isAgentTask: true,
            _agentTaskId: task.id,
            _agentTask: task,
            _agentLatestRun: latestByTask.get(task.id) || null,
        });
    }
    _invalidateEventsCache();
}

/** 从 Rust 拉取任务与运行记录并刷新日历投影。 */
async function todoRefreshAgentTasks() {
    if (!window.__TAURI__ || !window.__TAURI__.core || !currentRootPath) {
        _todoAgentTasks = [];
        _todoAgentRuns = [];
        _todoApplyAgentTaskProjection();
        if (_todoEarlyInitialized) todoRenderAll();
        return;
    }
    const seq = ++_todoAgentRefreshSeq;
    try {
        const [tasks, runs] = await Promise.all([
            window.__TAURI__.core.invoke('agent_schedule_list_tasks', { dirPath: currentRootPath }),
            window.__TAURI__.core.invoke('agent_schedule_list_runs', { dirPath: currentRootPath, limit: 100 }),
        ]);
        if (seq !== _todoAgentRefreshSeq) return;
        _todoAgentTasks = Array.isArray(tasks) ? tasks : [];
        _todoAgentRuns = Array.isArray(runs) ? runs : [];
    } catch (e) {
        console.warn('[schedule] 读取定时 Agent 任务失败:', e);
        return;
    }
    _todoApplyAgentTaskProjection();
    if (_todoEarlyInitialized) todoRenderAll();
}
window.todoRefreshAgentTasks = todoRefreshAgentTasks;

function _todoBindAgentEvents() {
    if (_todoAgentEventBound || !window.__TAURI__ || !window.__TAURI__.event) return;
    _todoAgentEventBound = true;
    window.__TAURI__.event.listen('agent_schedule:changed', () => {
        if (!_todoEarlyInitialized) return;
        todoRefreshAgentTasks();
    }).catch((e) => {
        _todoAgentEventBound = false;
        console.warn('[schedule] 绑定定时 Agent 事件失败:', e);
    });
}

// 本地调度器检查函数：仅清理已过期的提醒记录（到点判定已由 Rust 调度器完成）
function todoCheckScheduledEvents() {
    const now = new Date();
    for (const id of _remindedEventIds) {
        const ev = todoEvents.find(e => e.id === id);
        if (!ev || (ev.end && new Date(ev.end).getTime() + 300000 < now.getTime())) {
            _remindedEventIds.delete(id);
        }
    }
}
// 启动提醒：激活当前目录（Rust 后台调度器按分钟判定），前端监听 schedule:reminder 事件弹窗
let _reminderListenerBound = false;
function todoStartLocalScheduler() {
    if (!window.__TAURI__) return;
    ScheduleService.setActiveDir(currentRootPath).catch(e => console.error('激活日程提醒失败', e));
    _todoBindAgentEvents();
    if (!_reminderListenerBound) {
        _reminderListenerBound = true;
        window.__TAURI__.event.listen('schedule:reminder', (ev) => {
            const payload = (ev && ev.payload) || {};
            // 目录归属校验：只处理当前知识库目录的提醒，避免多目录/切换竞态下错弹
            if (payload.dir_path && payload.dir_path !== currentRootPath) return;
            const events = payload.events || [];
            for (const event of events) {
                if (_remindedEventIds.has(event.id)) continue;
                _remindedEventIds.add(event.id);
                todoShowReminder({
                    id: event.id, title: event.title,
                    start: event.start, end: event.end,
                    desc: event.desc || '', color: event.color || '',
                    cron: event.cron || '', cron_trigger: !!event.cron,
                    event_type: event.event_type || '',
                    _snoozeCount: 0
                });
            }
            todoCheckScheduledEvents();
        }).catch(e => console.error('监听日程提醒失败', e));
        // AI 工具 / 其他入口直写 DB 后经此事件通知前端全量刷新（UI 与 Rust 存储保持同步）
        window.__TAURI__.event.listen('schedule:changed', () => _reloadEventsFromRust())
            .catch(e => console.error('监听日程变更失败', e));
    }
}
// 数据变更后全量重拉（防抖：批量新增/删除时合并为一次刷新）
let _reloadEventsTimer = null;
function _reloadEventsFromRust() {
    if (_reloadEventsTimer) clearTimeout(_reloadEventsTimer);
    _reloadEventsTimer = setTimeout(async () => {
        _reloadEventsTimer = null;
        try {
            await todoLoadFromFile();
            _todoApplyAgentTaskProjection();
            _invalidateEventsCache();
            if (_todoEarlyInitialized) {
                todoRenderAll();
                todoUpdateLocalScheduler();
            }
        } catch (e) {
            console.error('日程数据变更刷新失败:', e);
        }
    }, 150);
}
// 停止提醒（原 TimerManager 轮询已移除，改为通知 Rust 调度器停止）
function todoStopLocalScheduler() {
    if (window.__TAURI__) {
        ScheduleService.clearActiveDir().catch(e => console.error('停止日程提醒失败', e));
    }
}
// 更新调度器（重启）
function todoUpdateLocalScheduler() {
    todoStartLocalScheduler();
}        // 显示日程提醒弹窗
function todoShowReminder(data) {
    // 判断是否为 Cron 重复提醒
    const isCron = data.cron_trigger === true || data.cron_trigger === 'true';
    // 先显示轻量通知
    const prefix = isCron ? '🔄 ' : '⏰ ';
    showNotification(`${prefix}日程提醒: ${data.title}`, 'success');
    // 移除旧的提醒弹窗，只保留最新一个
    document.querySelectorAll('.todo-reminder-overlay').forEach(el => el.remove());
    // 显示详细弹窗
    const overlay = document.createElement('div');
    overlay.className = 'todo-reminder-overlay';
    function todoFormatTime(date) {
        const month = String(date.getMonth() + 1).padStart(2, '0');
        const day = String(date.getDate()).padStart(2, '0');
        const hours = String(date.getHours()).padStart(2, '0');
        const minutes = String(date.getMinutes()).padStart(2, '0');
        return `${month}-${day} ${hours}:${minutes}`;
    }
    function todoFormatTime2(date) {
        const hours = String(date.getHours()).padStart(2, '0');
        const minutes = String(date.getMinutes()).padStart(2, '0');
        return `${hours}:${minutes}`;
    }
    const startTime = data.start ? todoFormatTime(new Date(data.start)) : '';
    const endTime = data.end ? todoFormatTime(new Date(data.end)) : '';
    // 单点提醒（闹钟）只显示一次时间；日程显示 起~止
    const isReminder = data.event_type === 'reminder';
    const timeStr = isReminder ? startTime : (startTime && endTime ? `${startTime} - ${endTime}` : '');
    const cronHint = isCron && data.cron ? `${escapeHtml(data.cron)}&nbsp;&nbsp;&nbsp;${todoParseCron(data.cron)}` : '';
    overlay.innerHTML = `
                <div class="todo-reminder-modal todo-${data.color || 'blue'}">
                    <div class="todo-reminder-header">
                        <span class="todo-reminder-title">🔔&nbsp;${escapeHtml(data.title)}</span>
                        <span class="todo-reminder-title-time">${todoFormatTime2(new Date())}</span>
                    </div>
                    <div class="todo-reminder-body">
                        ${timeStr ? `<div class="todo-reminder-time"><span>${escapeHtml(timeStr)}</span><span>${cronHint}</span></div>` : ''}
                        ${data.desc ? `<div class="todo-reminder-desc">${escapeHtml(data.desc)}</div>` : ''}
                    </div>
                    <div class="todo-reminder-footer">
                        <button class="btn btn-danger" onclick="this.closest('.todo-reminder-overlay').remove()">关闭</button>
                        ${isCron ? '' : (data._snoozeCount >= 2
            ? `<button class="btn btn-primary" onclick="todoConfirmReminder(this)">确认</button>`
            : `<button class="btn " onclick="todoSnoozeReminder(this, '${data.id}')">稍后提醒(5分钟)</button>`)}
                    </div>
                </div>
            `;
    document.body.appendChild(overlay);
    //声音提醒
    paySound();
}
// 稍后提醒：5 分钟后再次弹窗（纯前端临时定时器，不落库、不显示在日历/日程列表中）。
// 旧实现会创建 "[稍后提醒] xxx" 单点事件并落库——重启后 _isSnoozed 内存标记丢失，
// 该临时事件会以正常日程形态出现在界面中（用户不可见预期）。改为 TimerManager 定时
// 到点直接重新弹窗：界面零残留、无孤儿事件堆积；应用运行期间（含页面隐藏）可靠触发。
function todoSnoozeReminder(btn, eventId) {
    const overlay = btn.closest('.todo-reminder-overlay');
    if (overlay) overlay.remove();
    const event = todoEvents.find(e => e.id === eventId);
    if (!event) return;
    // 计数记回原事件（内存态）：连续"稍后提醒"递增，第 3 次弹窗起显示"确认"按钮
    event._snoozeCount = (event._snoozeCount || 0) + 1;
    const nextCount = event._snoozeCount;
    // 一次性定时器（TimerManager.setTimeout，触发后自动清理）；key 含事件 id 与时间戳避免同名覆盖
    const timerKey = `snooze-${eventId}-${Date.now()}`;
    TimerManager.setTimeout(timerKey, () => {
        todoShowReminder({
            id: event.id, title: event.title,
            start: event.start, end: event.end,
            desc: event.desc || '', color: event.color || '',
            cron: event.cron || '', cron_trigger: !!event.cron,
            event_type: event.event_type || '',
            _snoozeCount: nextCount
        });
    }, 5 * 60 * 1000);
    showNotification(`已设为 5 分钟后再次提醒：${event.title}`, 'info');
}
// 确认（最后提醒的按钮）：关闭弹窗，不创建新事件
function todoConfirmReminder(btn) {
    const overlay = btn.closest('.todo-reminder-overlay');
    if (overlay) overlay.remove();
}

/**
 * 页面加载后提前初始化日程后台服务（不依赖进入日历页面）
 * - 从文件加载日程数据
 * - 启动本地定时任务调度器
 */
async function todoEarlyInit() {
    if (_todoEarlyInitialized) return;
    await todoLoadFromFile();
    todoStartLocalScheduler();
    _todoEarlyInitialized = true;
}
function _formatShortDateTime(date) {
    const m = String(date.getMonth() + 1).padStart(2, '0');
    const d = String(date.getDate()).padStart(2, '0');
    const hh = String(date.getHours()).padStart(2, '0');
    const mm = String(date.getMinutes()).padStart(2, '0');
    return `${m}/${d} ${hh}:${mm}`;
}
async function updateTimeHeader() {
    if (window.__tauriInitPromise) {
        await window.__tauriInitPromise;
    }
    if (!isTauriVisit() || !navigator.userAgent.includes('Mac')) return;
    const timeDisplay = document.getElementById('header-time');
    if (timeDisplay) {
        TimerManager.set('header-time', () => {
            if (!isIdle()) {
                todoUpdateModalTime(timeDisplay);
            }
        }, 1000, true);
    }
}
async function updateTimeAll() {
    if (window.__tauriInitPromise) {
        await window.__tauriInitPromise;
    }
    if (!(isTauriVisit() && navigator.userAgent.includes('Mac'))) return;
    updateHeaderUpcoming();
}

// ---- 重要节日白名单（用于右上角预告） ----
const _IMP_FESTIVALS = new Set([
    '元旦', '春节', '清明节', '劳动节', '端午节', '中秋节', '国庆节',
    '元宵节', '七夕节', '重阳节', '除夕', '腊八节'
]);
let _nextFestivalCache = { days: Infinity, name: '' };
let _festivalCacheDate = '';

// 查找 cron 定时事件的下一次触发时间（高性能版）
// 通过解析 cron 字段 + 逐级跳过（月→日→时→分），避免逐日展开创建大量虚拟事件
function _findNextCronTime(todoE, afterMs) {
    if (!todoE.cron) return Infinity;
    // 1) 解析 cron 字段并缓存到事件对象上（仅首次解析）
    let p = todoE._cronParsed;
    if (!p) {
        const parts = todoE.cron.trim().split(/\s+/);
        if (parts.length !== 5) return Infinity;
        p = todoE._cronParsed = {
            months: new Set(_parseCronField(parts[3], 1, 12)),
            days: new Set(_parseCronField(parts[2], 1, 31)),
            dows: new Set(_parseCronField(parts[4], 0, 7)), // [0,7] 兼容周日 0/7
            hours: new Set(_parseCronField(parts[1], 0, 23)),
            mins: new Set(_parseCronField(parts[0], 0, 59)),
        };
        p.allMon = (p.months.size === 12);
        p.allDay = (p.days.size === 31);
        p.allDow = (p.dows.size >= 7); // [0,7] 范围共 8 个值，>=7 即可覆盖全部
        p.allHr = (p.hours.size === 24);
        p.allMin = (p.mins.size === 60);
        // 将常用 Set 转为预检布尔值，避免反复 .has() 调用（常数级优化）
        p._months = p.months; p._days = p.days; p._dows = p.dows;
        p._hours = p.hours; p._mins = p.mins;
    }
    const startMs = (todoE.start instanceof Date ? todoE.start : new Date(todoE.start)).getTime();
    const endMs = (todoE.end instanceof Date ? todoE.end : new Date(todoE.end)).getTime();
    let cursor = new Date(Math.max(afterMs + 60000, startMs)); // 至少从下一分钟开始
    cursor.setSeconds(0, 0);
    const limitMs = Math.min(startMs + 31622400000, endMs); // 上限 ≤ 1 年且 ≤ end
    const incDay = () => { cursor.setDate(cursor.getDate() + 1); cursor.setHours(0, 0, 0, 0); };
    const incMonth = () => { cursor.setMonth(cursor.getMonth() + 1); cursor.setDate(1); cursor.setHours(0, 0, 0, 0); };
    while (cursor.getTime() <= limitMs) {
        // ---- 月 ----
        if (!p.allMon && !p._months.has(cursor.getMonth() + 1)) { incMonth(); continue; }
        // ---- 日（月日 + 星期 均需匹配） ----
        if ((!p.allDay && !p._days.has(cursor.getDate())) ||
            (!p.allDow && !p._dows.has(cursor.getDay()) && !(cursor.getDay() === 0 && p._dows.has(7)))) { incDay(); continue; }
        // ---- 时 ----
        const ch = cursor.getHours();
        if (!p.allHr) {
            // 找下一个匹配的小时
            let found = false;
            for (let h = ch; h <= 23; h++) { if (p._hours.has(h)) { if (h !== ch) cursor.setHours(h, 0, 0, 0); found = true; break; } }
            if (!found) { incDay(); continue; }
        }
        // ---- 分 ----
        const cm = cursor.getMinutes();
        if (!p.allMin) {
            let found = false;
            for (let m = cm; m <= 59; m++) { if (p._mins.has(m)) { if (m !== cm) cursor.setMinutes(m, 0, 0); found = true; break; } }
            if (!found) { cursor.setHours(cursor.getHours() + 1, 0, 0, 0); continue; }
        }
        // ---- 全部匹配 → 命中 ----
        const t = cursor.getTime();
        if (t > afterMs && t >= startMs && t <= endMs) return t;
        // 当前时间已匹配，前进到下一分钟继续扫描
        cursor.setMinutes(cursor.getMinutes() + 1);
    }
    return Infinity;
}

function updateHeaderUpcoming() {
    const el = document.getElementById('upcomingEvent');
    const fel = document.getElementById('upcomingFestival');
    if (!el || !fel) return;
    const now = Date.now();
    // 1) 查找下一个日程事件（含一次性和 cron 定时事件）
    let nextEv = null, nextEvStart = Infinity, nextEvTime = null;
    if (todoEvents && todoEvents.length > 0) {
        for (let i = 0; i < todoEvents.length; i++) {
            const ev = todoEvents[i];
            if (_isSnoozeReminderEvent(ev)) continue; // 稍后提醒不参与头部预告
            let t = Infinity;
            if (ev.cron) {
                t = _findNextCronTime(ev, now);
            } else if (ev.start && typeof ev.start.getTime === 'function') {
                t = ev.start.getTime();
            }
            if (t > now && t < nextEvStart) {
                nextEvStart = t;
                nextEv = ev;
                nextEvTime = new Date(t);
            }
        }
    }
    el.textContent = nextEv ? `${_formatShortDateTime(nextEvTime)} ${nextEv.title}` : '';
    // 2) 查找下一个重要节日（每日缓存）
    const today = new Date();
    const cacheKey = `${today.getFullYear()}-${today.getMonth()}-${today.getDate()}`;
    let festival = _nextFestivalCache;
    if (_festivalCacheDate !== cacheKey) {
        festival = { days: Infinity, name: '' };
        for (let i = 1; i <= 365; i++) {
            const d = new Date(today);
            d.setDate(today.getDate() + i);
            const info = _getDayLunarInfo(d.getFullYear(), d.getMonth() + 1, d.getDate());
            let name = '';
            if (info.festival && _IMP_FESTIVALS.has(info.festival)) {
                name = info.festival;
            } else if (info.holiday && info.holiday.holiday === true && _IMP_FESTIVALS.has(info.holiday.name)) {
                name = info.holiday.name;
            }
            if (name) { festival = { days: i, name }; break; }
        }
        _nextFestivalCache = festival;
        _festivalCacheDate = cacheKey;
    }
    if (festival.name) {
        fel.textContent = festival.days <= 1
            ? (festival.days === 0 ? `今天${festival.name}` : `明天${festival.name}`)
            : `${festival.name}: ${festival.days}天后`;
    } else {
        fel.textContent = '';
    }
}

// ─────────────────────────── 日程悬浮详情面板 ───────────────────────────
// 交互契约：
// - 悬停 180ms 才显示（鼠标扫过一排日程时不闪）；已有面板时切换目标立即换内容；
// - 面板贴在色块**右侧 10px**，右侧放不下翻到左侧；纵向居中并夹在视口内；
// - 鼠标从色块移到面板上不关闭（可选中/复制文字）；离开两者 160ms 后关闭；
// - 滚动、缩放、Esc、拖拽、点击页面都会立即关闭；
// - 面板是**单例**（document.body 下一个节点），不参与日历布局，不影响拖拽与点选。
let _todoPopoverEl = null;
let _todoPopoverAnchor = null;
let _todoPopoverShowTimer = null;
let _todoPopoverHideTimer = null;
let _todoPopoverBound = false;

const _TODO_POPOVER_SELECTOR = '.todo-month-event, .todo-week-event, .todo-event-item, .todo-gantt-bar, .todo-gantt-diamond, .todo-gantt-row';
const _TODO_POPOVER_GAP = 10;
const _TODO_POPOVER_PAD = 8;
const _TODO_COLOR_HEX = {
    blue: 'var(--color-primary)',
    purple: '#7B61FF',
    green: '#10B981',
    orange: '#F59E0B',
    red: '#EF4444',
    agent: '#0D9488'
};

/** 悬浮面板锚点属性（data-event-id / data-cron-time）；cron 实例额外记本次实例时间戳 */
function _todoHoverAttrs(todoE) {
    const cronMs = todoE._isCronVirtual && todoE._cronTime instanceof Date
        ? todoE._cronTime.getTime()
        : null;
    return ` data-event-id="${escapeHtml(String(todoE.id))}"` + (cronMs ? ` data-cron-time="${cronMs}"` : '');
}

function _todoPad2(n) {
    return String(n).padStart(2, '0');
}

function _todoHM(d) {
    return `${_todoPad2(d.getHours())}:${_todoPad2(d.getMinutes())}`;
}

function _todoShortDateTime(d) {
    return `${_todoPad2(d.getMonth() + 1)}-${_todoPad2(d.getDate())} ${_todoHM(d)}`;
}

/** 把后端 "YYYY-MM-DDTHH:MM" 压成 "MM-DD HH:MM"；解析失败原样返回 */
function _todoFormatStamp(raw) {
    const s = String(raw || '');
    const m = s.match(/^\d{4}-(\d{2})-(\d{2})T(\d{2}):(\d{2})/);
    return m ? `${m[1]}-${m[2]} ${m[3]}:${m[4]}` : s;
}

function _todoDurationText(minutes) {
    if (minutes <= 0) return '0 分钟';
    if (minutes < 60) return `${minutes} 分钟`;
    const h = Math.floor(minutes / 60);
    const m = minutes % 60;
    return m ? `${h} 小时 ${m} 分` : `${h} 小时`;
}

function _todoBaseName(path) {
    return String(path || '').split(/[\\/]/).pop() || String(path || '');
}

function _todoTypeLabel(type) {
    const map = { meeting: '会议', focus: '专注', personal: '个人', task: '任务', work: '工作', reminder: '提醒', agent_task: '定时 Agent' };
    return map[String(type || '').toLowerCase()] || '日程';
}

function _todoEnergyLabel(energy) {
    const map = { deep_work: '深度工作', shallow: '浅层工作', rest: '休息' };
    return map[String(energy || '').toLowerCase()] || String(energy || '');
}

function _todoPriorityChip(priority) {
    const p = String(priority || '').toLowerCase();
    if (p === 'high') return { text: '高优先级', cls: 'is-priority-high' };
    if (p === 'medium') return { text: '中优先级', cls: 'is-priority-medium' };
    if (p === 'low') return { text: '低优先级', cls: '' };
    return null;
}

function _todoStatusChip(start, end, virtual) {
    if (virtual) return { text: '重复实例', cls: '' };
    const now = Date.now();
    const s = start.getTime();
    const e = end ? end.getTime() : s;
    if (now < s) return { text: '未开始', cls: '' };
    if (now > e) return { text: '已结束', cls: '' };
    return { text: '进行中', cls: 'is-status-running' };
}

function _todoTimeRangeText(start, end, isReminder) {
    const now = new Date();
    const sameDay = start.toDateString() === now.toDateString();
    const day = sameDay ? '今天' : `${start.getMonth() + 1}月${start.getDate()}日`;
    const t1 = _todoHM(start);
    if (isReminder || !end) return `${day} ${t1} · 单点提醒`;
    const minutes = Math.max(0, Math.round((end.getTime() - start.getTime()) / 60000));
    if (minutes <= 0) return `${day} ${t1}`;
    return `${day} ${t1}–${_todoHM(end)} · ${_todoDurationText(minutes)}`;
}

/** 悬浮面板用 SVG 图标（统一 24 网格、描边风格） */
const _TODO_POPOVER_ICONS = {
    clock: '<circle cx="12" cy="12" r="9"></circle><path d="M12 7v5l3 2"></path>',
    repeat: '<path d="m17 2 4 4-4 4"></path><path d="M3 11v-1a4 4 0 0 1 4-4h14"></path><path d="m7 22-4-4 4-4"></path><path d="M21 13v1a4 4 0 0 1-4 4H3"></path>',
    bell: '<path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"></path><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"></path>',
    bellOff: '<path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"></path><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"></path><path d="m3 3 18 18"></path>',
    alarm: '<circle cx="12" cy="13" r="8"></circle><path d="M12 9v4l2 2"></path><path d="M5 3 2 6"></path><path d="m22 6-3-3"></path><path d="M6.38 18.7 4 21"></path><path d="m17.64 18.67 2.36 2.36"></path>',
    sparkles: '<path d="M12 3l1.8 4.7L18.5 9.5l-4.7 1.8L12 16l-1.8-4.7L5.5 9.5l4.7-1.8L12 3z"></path><path d="M19 15l.9 2.3L22 18l-2.1.7L19 21l-.9-2.3L16 18l2.1-.7L19 15z"></path>',
    file: '<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"></path><path d="M14 2v6h6"></path>',
    check: '<rect x="3" y="3" width="18" height="18" rx="2"></rect><path d="m9 12 2 2 4-4"></path>',
    branch: '<path d="M6 3v12"></path><circle cx="18" cy="6" r="3"></circle><circle cx="6" cy="18" r="3"></circle><path d="M18 9a9 9 0 0 1-9 9"></path>'
};

function _todoPopoverIcon(name) {
    const body = _TODO_POPOVER_ICONS[name] || '';
    return `<svg class="todo-popover-ico-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;
}

function _todoPopoverRow(icon, text) {
    return `<div class="todo-popover-row"><span class="todo-popover-ico">${_todoPopoverIcon(icon)}</span><span class="todo-popover-txt">${escapeHtml(String(text))}</span></div>`;
}

/** 渲染面板内容（信息优先级：类型/优先级/状态 → 标题 → 时间 → 重复/提醒 → 描述 → 关联/AI → 元信息） */
function _todoPopoverRender(ctx) {
    const { ev, start, end, virtual } = ctx;
    const color = _TODO_COLOR_HEX[ev.color] || _TODO_COLOR_HEX.blue;
    const isAgentTask = !!ev._isAgentTask || ev.event_type === 'agent_task';

    const chips = [`<span class="todo-popover-chip">${escapeHtml(_todoTypeLabel(ev.event_type))}</span>`];
    const pr = _todoPriorityChip(ev.priority);
    if (pr) chips.push(`<span class="todo-popover-chip ${pr.cls}">${pr.text}</span>`);
    const st = _todoStatusChip(start, end, virtual);
    if (st) chips.push(`<span class="todo-popover-chip ${st.cls}">${st.text}</span>`);

    const rows = [_todoPopoverRow('clock', _todoTimeRangeText(start, end, ev.event_type === 'reminder'))];
    if (ev.cron) {
        const serverNext = isAgentTask && ev._agentTask && ev._agentTask.next_run_at;
        const next = serverNext || _findNextCronTime(ev, Date.now());
        const nextText = Number.isFinite(next) ? ` · 下次 ${_todoShortDateTime(new Date(next))}` : '';
        rows.push(_todoPopoverRow('repeat', `${todoParseCron(ev.cron)}${nextText}`));
    }
    if (isAgentTask) {
        const at = ev._agentTask || {};
        const autoMode = !(at.skills || []).length && !(at.tools || []).length;
        const modeText = autoMode
            ? '自动选择'
            : `自定义（技能 ${(at.skills || []).length} · 手选工具 ${(at.tools || []).length}）`;
        const permText = at.allow_writes ? '完整权限' : '只读';
        rows.push(_todoPopoverRow('sparkles', `定时 Agent · ${modeText} · ${permText}`));
        const lr = ev._agentLatestRun;
        if (lr) {
            const stText = ({ success: '成功', failed: '失败', cancelled: '已取消', missed: '错过', interrupted: '已中断', running: '运行中', queued: '排队中' })[lr.status] || lr.status || '';
            const sm = String(lr.result_summary || lr.error_message || '').replace(/\s+/g, ' ').trim();
            rows.push(_todoPopoverRow('bell', `最近运行：${stText}${sm ? ' · ' + (sm.length > 80 ? sm.slice(0, 80) + '…' : sm) : ''}`));
        }
        rows.push(_todoPopoverRow('bell', '点击编辑/删除任务；完成后按任务设置通知'));
    } else if (ev.event_type === 'reminder') {
        rows.push(_todoPopoverRow('bell', '到点弹窗提醒'));
    } else if (ev.notify === false) {
        rows.push(_todoPopoverRow('bellOff', '不提醒'));
    } else {
        const before = Number(ev.notify_before) || 0;
        rows.push(_todoPopoverRow('alarm', before > 0 ? `提前 ${before} 分钟提醒` : '开始时提醒'));
    }

    let html = `<div class="todo-popover-head"><span class="todo-popover-dot" style="background:${color}"></span>${chips.join('')}</div>`;
    html += `<div class="todo-popover-title">${escapeHtml(ev.title || '(无标题)')}</div>`;
    html += rows.join('');

    const desc = String(ev.desc || '').trim();
    const related = ev.related || {};
    const docs = Array.isArray(related.docs) ? related.docs : [];
    const tasks = Array.isArray(related.tasks) ? related.tasks : [];
    const git = Array.isArray(related.git) ? related.git : [];
    const ai = ev.ai || {};
    const aiBits = [];
    if (ai.energy) aiBits.push(_todoEnergyLabel(ai.energy));
    if (ai.category) aiBits.push(String(ai.category));
    if (Number(ai.estimated_hours) > 0) aiBits.push(`预计 ${Number(ai.estimated_hours)} 小时`);

    if (desc || docs.length || tasks.length || git.length || aiBits.length) {
        html += '<div class="todo-popover-sep"></div>';
    }
    if (desc) {
        html += `<div class="todo-popover-desc">${escapeHtml(desc)}</div>`;
    }
    if (docs.length || tasks.length || git.length) {
        const tags = [];
        docs.slice(0, 3).forEach(d => {
            tags.push(`<span class="todo-popover-tag" title="${escapeHtml(String(d))}">${_todoPopoverIcon('file')}${escapeHtml(_todoBaseName(d))}</span>`);
        });
        tasks.slice(0, 3).forEach(t => {
            tags.push(`<span class="todo-popover-tag" title="${escapeHtml(String(t))}">${_todoPopoverIcon('check')}${escapeHtml(String(t))}</span>`);
        });
        git.slice(0, 2).forEach(g => {
            tags.push(`<span class="todo-popover-tag" title="${escapeHtml(String(g))}">${_todoPopoverIcon('branch')}${escapeHtml(String(g))}</span>`);
        });
        const more = docs.length + tasks.length + git.length - tags.length;
        if (more > 0) tags.push(`<span class="todo-popover-tag">+${more}</span>`);
        html += `<div class="todo-popover-tags">${tags.join('')}</div>`;
    }
    if (aiBits.length) {
        html += _todoPopoverRow('sparkles', aiBits.join(' · '));
    }
    const stamp = ev.updated_at || ev.created_at;
    if (stamp) {
        html += `<div class="todo-popover-meta">更新于 ${escapeHtml(_todoFormatStamp(stamp))}</div>`;
    }
    return html;
}

function _todoPopoverEnsure() {
    if (_todoPopoverEl && _todoPopoverEl.isConnected) return _todoPopoverEl;
    const el = document.createElement('div');
    el.className = 'todo-popover';
    el.setAttribute('role', 'tooltip');
    el.setAttribute('aria-hidden', 'true');
    el.addEventListener('mouseenter', () => {
        if (_todoPopoverHideTimer) {
            clearTimeout(_todoPopoverHideTimer);
            _todoPopoverHideTimer = null;
        }
    });
    el.addEventListener('mouseleave', (e) => {
        const to = e.relatedTarget;
        // 移回任一日程或面板内部：不关（交回 mouseover/mouseleave 流程）
        if (to && to.closest && to.closest(_TODO_POPOVER_SELECTOR)) return;
        _todoPopoverHide(false);
    });
    document.body.appendChild(el);
    _todoPopoverEl = el;
    return el;
}

/** 从被 hover 的色块解析出事件与本次展示的时间范围 */
function _todoPopoverResolve(chip) {
    const ds = chip.dataset || {};
    const id = ds.eventId;
    if (!id) return null;
    const ev = todoEvents.find(e => e.id === id);
    if (!ev) return null;
    const cronMs = ds.cronTime ? Number(ds.cronTime) : NaN;
    if (Number.isFinite(cronMs) && cronMs > 0) {
        const start = new Date(cronMs);
        return { ev, start, end: new Date(start.getTime() + 30 * 60000), virtual: true };
    }
    const start = ev.start instanceof Date ? ev.start : new Date(ev.start);
    if (isNaN(start.getTime())) return null;
    let end = ev.end instanceof Date ? ev.end : new Date(ev.end);
    if (isNaN(end.getTime())) end = null;
    return { ev, start, end, virtual: false };
}

function _todoPopoverPlace(chip) {
    const el = _todoPopoverEl;
    if (!el || !chip) return;
    const rect = chip.getBoundingClientRect();
    const w = el.offsetWidth;
    const h = el.offsetHeight;
    const vw = window.innerWidth;
    const vh = window.innerHeight;

    // 水平：优先右侧，放不下翻左侧，最后夹进视口
    let left = rect.right + _TODO_POPOVER_GAP;
    if (left + w > vw - _TODO_POPOVER_PAD) left = rect.left - w - _TODO_POPOVER_GAP;
    left = Math.max(_TODO_POPOVER_PAD, Math.min(left, vw - w - _TODO_POPOVER_PAD));

    // 垂直：与色块垂直居中对齐，再夹进视口
    let top = rect.top + rect.height / 2 - h / 2;
    top = Math.max(_TODO_POPOVER_PAD, Math.min(top, vh - h - _TODO_POPOVER_PAD));

    el.style.left = `${Math.round(left)}px`;
    el.style.top = `${Math.round(top)}px`;
}

function _todoPopoverShow(chip) {
    // 在日程之间移动时取消待执行的隐藏，避免面板闪退
    if (_todoPopoverHideTimer) {
        clearTimeout(_todoPopoverHideTimer);
        _todoPopoverHideTimer = null;
    }
    const ctx = _todoPopoverResolve(chip);
    if (!ctx) return;
    const el = _todoPopoverEnsure();
    el.innerHTML = _todoPopoverRender(ctx);
    el.classList.add('todo-popover-visible');
    el.setAttribute('aria-hidden', 'false');
    _todoPopoverAnchor = chip;
    _todoPopoverPlace(chip);
}

function _todoPopoverHide(immediate) {
    if (_todoPopoverShowTimer) {
        clearTimeout(_todoPopoverShowTimer);
        _todoPopoverShowTimer = null;
    }
    if (_todoPopoverHideTimer) {
        clearTimeout(_todoPopoverHideTimer);
        _todoPopoverHideTimer = null;
    }
    const el = _todoPopoverEl;
    if (!el) return;
    const doHide = () => {
        el.classList.remove('todo-popover-visible');
        el.setAttribute('aria-hidden', 'true');
        _todoPopoverAnchor = null;
    };
    if (immediate) doHide();
    else _todoPopoverHideTimer = setTimeout(doHide, 160);
}

function _todoPopoverBind() {
    if (_todoPopoverBound) return;
    _todoPopoverBound = true;

    const chipOf = (node) => (node && node.closest) ? node.closest(_TODO_POPOVER_SELECTOR) : null;

    document.addEventListener('mouseover', (e) => {
        const chip = chipOf(e.target);
        if (!chip) return;
        // 拖拽中不弹面板（避免挡住放置目标）
        if (document.querySelector('.todo-dragging')) {
            _todoPopoverHide(true);
            return;
        }
        if (chip === _todoPopoverAnchor) return;
        if (_todoPopoverShowTimer) {
            clearTimeout(_todoPopoverShowTimer);
            _todoPopoverShowTimer = null;
        }
        const visible = _todoPopoverEl && _todoPopoverEl.classList.contains('todo-popover-visible');
        if (visible) {
            // 已有面板：直接换内容，不做延迟（否则在相邻日程间移动会明显迟滞）
            _todoPopoverShow(chip);
            return;
        }
        _todoPopoverShowTimer = setTimeout(() => {
            _todoPopoverShowTimer = null;
            if (!chip.isConnected) return;
            _todoPopoverShow(chip);
        }, 180);
    }, true);

    document.addEventListener('mouseout', (e) => {
        const chip = chipOf(e.target);
        if (!chip) return;
        const to = e.relatedTarget;
        if (to && to === _todoPopoverEl) return;
        if (to && to.closest && to.closest('.todo-popover')) return;
        // 直接移到另一个日程：交给 mouseover 处理切换
        if (chipOf(to)) return;
        _todoPopoverHide(false);
    }, true);

    document.addEventListener('mousedown', (e) => {
        if (_todoPopoverEl && _todoPopoverEl.contains(e.target)) return;
        _todoPopoverHide(true);
    }, true);
    document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape') _todoPopoverHide(true);
    });
    window.addEventListener('scroll', (e) => {
        // 面板自身滚动（内容超长）不要关掉它
        if (_todoPopoverEl && e.target && e.target.nodeType === 1 && _todoPopoverEl.contains(e.target)) return;
        _todoPopoverHide(true);
    }, true);
    window.addEventListener('resize', () => _todoPopoverHide(true));
    document.addEventListener('dragstart', () => _todoPopoverHide(true), true);
}

_todoPopoverBind();

/* ══════════════════════════════════════════════════════════
   甘特图视图（窗口式时间轴，与日历视图互斥）
   - 开关：顶栏「甘特图」左右滑动开关：关=日历，开=甘特图
   - X 轴只显示当前时段：
       日视图 = 当天 00:00–24:00
       周视图 = 周一 00:00–周日 24:00
       月视图 = 月初 00:00–月末 24:00
   - 月/周/日按钮在甘特图下切换时段粒度；‹ › 前后翻页；今天回到今天
   - 悬停统一复用日历信息面板；左侧行 ↔ 右侧节点双向高亮
   - 单击编辑；不做拖拽
   ══════════════════════════════════════════════════════════ */
let _todoGanttScale = 'day';
let _todoGanttSearch = '';
let _todoGanttCtx = null;
let _todoGanttDate = new Date();
let _todoGanttResizeTimer = null;
let _todoGanttSearchTimer = null;

const _TODO_GANTT_ROW_H = 34;
let _todoGanttZoomX = 3; // 时间轴缩放倍数（默认 3 倍，滚轮 1–12 动态调节）

function _todoGanttStartOfDay(d) {
    const x = new Date(d);
    x.setHours(0, 0, 0, 0);
    return x;
}
function _todoGanttFmtHM(d) {
    return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}
function _todoGanttEscape(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({
        '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
    }[c]));
}
function _todoGanttIsReminder(todoE) {
    return !!todoE && todoE.event_type === 'reminder';
}
function _todoGanttScaleLabel() {
    return { day: '日', week: '周', month: '月' }[_todoGanttScale] || '日';
}

/** 当前时段窗口：日=当天 0–24；周=周一 0 点–周日 24 点；月=月初–月末 */
function _todoGanttWindow() {
    const scale = _todoGanttScale;
    const d = new Date(_todoGanttDate);
    let start;
    let end;
    let title;
    if (scale === 'day') {
        start = new Date(d.getFullYear(), d.getMonth(), d.getDate(), 0, 0, 0, 0);
        end = new Date(d.getFullYear(), d.getMonth(), d.getDate() + 1, 0, 0, 0, 0);
    } else if (scale === 'week') {
        const offset = (d.getDay() + 6) % 7; // 周一=0
        start = new Date(d.getFullYear(), d.getMonth(), d.getDate() - offset, 0, 0, 0, 0);
        end = new Date(start.getFullYear(), start.getMonth(), start.getDate() + 7, 0, 0, 0, 0);
    } else {
        start = new Date(d.getFullYear(), d.getMonth(), 1, 0, 0, 0, 0);
        end = new Date(d.getFullYear(), d.getMonth() + 1, 1, 0, 0, 0, 0);
    }
    title = todoPeriodTitle(start, scale);
    return { start, end, title, scale };
}

/** cron 日程在当前窗口内的每次发生 */
function _todoGanttOccurrences(todoE, win) {
    if (!todoE.cron) return [];
    const out = [];
    // cron 的 start/end 是重复区间，不是单次时长；单次按 30 分钟展示（与日历悬浮面板一致）
    const duration = 30 * 60000;
    const from = _todoGanttStartOfDay(new Date(win.start));
    for (let day = new Date(from); day < win.end; day.setDate(day.getDate() + 1)) {
        const occ = _expandCronEventsForDate(todoE, new Date(day));
        occ.forEach((item) => {
            const t = item._cronTime instanceof Date ? item._cronTime : new Date(item._cronTime);
            if (t >= win.start && t < win.end) {
                out.push({ start: t, end: new Date(t.getTime() + duration) });
            }
        });
        if (out.length >= 300) break;
    }
    return out;
}

/** 当前窗口内需要展示的日程行 */
function _todoGanttRows(win) {
    const rows = [];
    todoEvents.forEach((todoE) => {
        if (_isSnoozeReminderEvent(todoE) || !todoE.start || !todoE.end) return;
        const start = new Date(todoE.start);
        const end = new Date(todoE.end);
        if (todoE.cron) {
            const occ = _todoGanttOccurrences(todoE, win);
            if (occ.length) rows.push({ ev: todoE, occ });
        } else if (end > win.start && start < win.end) {
            rows.push({ ev: todoE, occ: null });
        }
    });
    // 需求：日视图按「当天发生时间」0–23 点排序（cron 取当天首次发生时间，避免按
    // 重复区间起点排错位）；周/月视图按绝对开始时间排序
    if (win.scale === 'day') {
        const dayKey = (row) => {
            if (row.ev.cron && row.occ && row.occ.length) {
                const t = row.occ[0].start;
                return t.getHours() * 60 + t.getMinutes();
            }
            const s = new Date(row.ev.start);
            return s.getHours() * 60 + s.getMinutes();
        };
        return rows.sort((a, b) => dayKey(a) - dayKey(b) || new Date(a.ev.start) - new Date(b.ev.start));
    }
    return rows.sort((a, b) => new Date(a.ev.start) - new Date(b.ev.start));
}

function _todoGanttHideTip() {
    _todoPopoverHide(true);
}

/** 让顶栏「月/周/日」按钮反映当前甘特图时段粒度 */
function _todoGanttSyncViewButtons() {
    document.querySelectorAll('.todo-view-btn').forEach((b) => {
        b.classList.toggle('todo-active', b.dataset.view === _todoGanttScale);
    });
}

/** 切换甘特图时段粒度：日 / 周 / 月（保持当前定位日期） */
function _todoGanttSetScale(scale) {
    if (!['day', 'week', 'month'].includes(scale)) return;
    _todoGanttHideTip();
    _todoGanttScale = scale;
    _todoGanttSyncViewButtons();
    todoRenderGantt();
}

/**
 * 滚轮缩放时间刻度：向上滚放大、向下滚缩小（1–12 倍）。
 * 以鼠标指针下的时刻为锚点——缩放后该时刻仍停留在指针位置，便于围绕感兴趣的时间放大。
 * Ctrl/Cmd/Shift 修饰键不拦截（保留浏览器原生行为：页面缩放/横向滚动）。
 */
function _todoGanttWheelZoom(e) {
    const ctx = _todoGanttCtx;
    if (!ctx || !ctx.win || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const factor = e.deltaY < 0 ? 1.15 : 1 / 1.15;
    const next = Math.min(12, Math.max(1, _todoGanttZoomX * factor));
    if (next === _todoGanttZoomX) return;
    _todoGanttZoomX = next;

    const rect = ctx.scroll.getBoundingClientRect();
    const mouseX = Math.max(0, Math.min(rect.width, e.clientX - rect.left));
    const oldW = Math.max(1, ctx.width);
    // 鼠标下的时刻在总宽中的比例（缩放前后保持）
    const frac = (ctx.scroll.scrollLeft + mouseX) / oldW;

    ctx.width = rect.width * _todoGanttZoomX;
    ctx.viewW = rect.width;
    ctx.pxPerMs = ctx.width / Math.max(1, ctx.win.end - ctx.win.start);
    ctx.xOf = (t) => (t - ctx.win.start) * ctx.pxPerMs;
    _todoGanttDrawAxis(ctx);
    _todoGanttDrawBars(ctx);

    const maxScroll = Math.max(0, ctx.scroll.scrollWidth - ctx.scroll.clientWidth);
    ctx.scroll.scrollLeft = Math.max(0, Math.min(maxScroll, frac * ctx.width - mouseX));
    const axisWrap = ctx.axis.parentElement;
    if (axisWrap) axisWrap.scrollLeft = ctx.scroll.scrollLeft;
    e.preventDefault();
}

/** 甘特图前后翻页：日 ±1 天，周 ±7 天，月 ±1 月 */
function todoGanttShift(delta) {
    const d = new Date(_todoGanttDate);
    if (_todoGanttScale === 'day') {
        d.setDate(d.getDate() + delta);
    } else if (_todoGanttScale === 'week') {
        d.setDate(d.getDate() + delta * 7);
    } else {
        d.setDate(1);
        d.setMonth(d.getMonth() + delta);
    }
    _todoGanttDate = d;
    todoRenderGantt();
}

function todoGanttGoToday() {
    _todoGanttDate = new Date();
    todoRenderGantt();
}

/** 打开 / 关闭甘特图（force=true 打开，false 关闭） */
function todoToggleGantt(force) {
    const next = typeof force === 'boolean' ? force : !_todoGanttOpen;
    const main = todo$('todo-ganttMain');
    const cal = todo$('todo-calendarMain');
    const side = todo$('todo-sidebar');
    const btn = todo$('todo-ganttBtn');
    if (!main || !cal || !side) return;
    _todoGanttOpen = next;
    if (next) {
        cal.style.display = 'none';
        side.style.display = 'none';
        main.style.display = 'grid';
        if (btn) { btn.classList.add('todo-active'); btn.setAttribute('aria-checked', 'true'); }
        _todoGanttScale = 'day'; // 进入甘特图默认「日」
        _todoGanttDate = new Date();
        _todoGanttSearch = '';
        _todoGanttSyncViewButtons();
        todoRenderGantt();
    } else {
        main.style.display = 'none';
        main.innerHTML = '';
        if (_todoGanttSearchTimer) { clearTimeout(_todoGanttSearchTimer); _todoGanttSearchTimer = null; }
        _todoGanttCtx = null;
        cal.style.display = '';
        side.style.display = '';
        if (btn) { btn.classList.remove('todo-active'); btn.setAttribute('aria-checked', 'false'); }
        _todoGanttHideTip();
        // 日历视图默认回到「月」
        const monthBtn = document.querySelector('.todo-view-btn[data-view="month"]');
        todoSwitchView('month', monthBtn ? { target: monthBtn } : undefined);
    }
}

function todoRenderGantt() {
    const host = todo$('todo-ganttMain');
    if (!host) return;
    _todoGanttHideTip();
    const win = _todoGanttWindow();
    const allRows = _todoGanttRows(win);
    const keyword = _todoGanttSearch.trim().toLowerCase();
    const rows = allRows.filter((r) => !keyword
        || String(r.ev.title || '').toLowerCase().includes(keyword)
        || String(r.ev.desc || '').toLowerCase().includes(keyword));

    host.innerHTML = `
        <div class="todo-gantt-toolbar">
            <span class="todo-gantt-range" id="todo-ganttRange"></span>
            <span class="todo-gantt-spacer"></span>
            <input class="todo-gantt-search" id="todo-ganttSearch" placeholder="搜索日程…" value="${_todoGanttEscape(_todoGanttSearch)}">
        </div>
        <div class="todo-gantt-board">
            <div class="todo-gantt-list">
                <div class="todo-gantt-listhead"><span>日程</span><span class="todo-gantt-listhead-time">时间</span></div>
                <div class="todo-gantt-rows" id="todo-ganttRows"></div>
            </div>
            <div class="todo-gantt-time">
                <div class="todo-gantt-axiswrap">
                    <div class="todo-gantt-axis" id="todo-ganttAxis"></div>
                </div>
                <div class="todo-gantt-scroll" id="todo-ganttScroll">
                    <div class="todo-gantt-canvas" id="todo-ganttCanvas"></div>
                </div>
                <div class="todo-gantt-legend">
                    <span class="todo-gantt-legend-k"><span class="todo-gantt-legend-sw" style="background:${TODO_COLORS.blue.monthBg};border:1px solid ${TODO_COLORS.blue.monthText};"></span>蓝</span>
                    <span class="todo-gantt-legend-k"><span class="todo-gantt-legend-sw" style="background:${TODO_COLORS.purple.monthBg};border:1px solid ${TODO_COLORS.purple.monthText};"></span>紫</span>
                    <span class="todo-gantt-legend-k"><span class="todo-gantt-legend-sw" style="background:${TODO_COLORS.green.monthBg};border:1px solid ${TODO_COLORS.green.monthText};"></span>绿</span>
                    <span class="todo-gantt-legend-k"><span class="todo-gantt-legend-sw" style="background:${TODO_COLORS.orange.monthBg};border:1px solid ${TODO_COLORS.orange.monthText};"></span>橙</span>
                    <span class="todo-gantt-legend-k"><span class="todo-gantt-legend-sw" style="background:${TODO_COLORS.red.monthBg};border:1px solid ${TODO_COLORS.red.monthText};"></span>红</span>
                    <span class="todo-gantt-legend-k"><span class="as-agent-swatch"></span>定时 Agent</span>
                    <span class="todo-gantt-legend-k">
                        <svg class="todo-gantt-legend-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                            <path d="m17 2 4 4-4 4"></path>
                            <path d="M3 11v-1a4 4 0 0 1 4-4h14"></path>
                            <path d="m7 22-4-4 4-4"></path>
                            <path d="M21 13v1a4 4 0 0 1-4 4H3"></path>
                        </svg>cron定时
                    </span>
                    <span class="todo-gantt-legend-k">
                        <svg class="todo-gantt-legend-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                            <path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"></path>
                            <path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"></path>
                        </svg>提醒
                    </span>
                </div>
            </div>
        </div>`;

    const scroll = todo$('todo-ganttScroll');
    const axis = todo$('todo-ganttAxis');
    const canvas = todo$('todo-ganttCanvas');
    const rowsEl = todo$('todo-ganttRows');
    if (!scroll || !axis || !canvas || !rowsEl) return;

    const viewW = Math.max(320, scroll.clientWidth);
    // 时间轴总宽 = 可视宽度 × 当前缩放（默认 3 倍；滚轮 1–12 动态调整）
    const width = viewW * _todoGanttZoomX;
    const pxPerMs = width / Math.max(1, win.end - win.start);
    const ctx = {
        win, rows, allRows, scroll, axis, canvas, rowsEl,
        width, viewW, rowH: _TODO_GANTT_ROW_H, pxPerMs,
        xOf: (t) => (t - win.start) * pxPerMs
    };
    _todoGanttCtx = ctx;

    // 工具栏文案
    const rangeEl = todo$('todo-ganttRange');
    if (rangeEl) {
        const countText = keyword
            ? `匹配 ${rows.length} / 共 ${allRows.length}`
            : `共 ${allRows.length}`;
        rangeEl.innerHTML = `范围 <b>${win.title}</b> · ${countText} 个日程`;
    }
    const headerEl = todo$('todo-currentDate');
    if (headerEl) headerEl.textContent = win.title;

    // 左侧行
    _todoGanttRenderRows(ctx);

    _todoGanttDrawAxis(ctx);
    _todoGanttDrawBars(ctx);

    // 滚动同步（垂直）
    scroll.addEventListener('scroll', () => {
        rowsEl.scrollTop = scroll.scrollTop;
        _todoGanttHideTip();
    });
    rowsEl.addEventListener('scroll', () => {
        scroll.scrollTop = rowsEl.scrollTop;
    });

    // ── 横向滚动：时间轴刻度随画布同步 ──
    // 刻度在 axiswrap（overflow:hidden）里不随滚动容器走；宽度放大后必须手动同步
    // scrollLeft，否则刻度停死在 0 点区域、与画布错位。
    const axisWrap = axis.parentElement;
    const syncAxisX = () => { if (axisWrap) axisWrap.scrollLeft = scroll.scrollLeft; };
    // 初始位置：日视图定位到「当前时间」所在视口（默认停在 0 点会让用户以为只有早上）
    if (win.scale === 'day') {
        const now = new Date();
        const frac = (now.getHours() * 60 + now.getMinutes()) / 1440;
        const maxScroll = Math.max(0, scroll.scrollWidth - scroll.clientWidth);
        scroll.scrollLeft = Math.max(0, Math.min(maxScroll, frac * width - viewW / 2));
    }
    scroll.addEventListener('scroll', syncAxisX);
    syncAxisX();
    // 滚轮缩放时间刻度（普通滚轮=缩放；Ctrl/Cmd/Shift 修饰键保留浏览器原生行为）
    scroll.addEventListener('wheel', _todoGanttWheelZoom, { passive: false });
    axis.addEventListener('wheel', _todoGanttWheelZoom, { passive: false });

    const searchInput = todo$('todo-ganttSearch');
    if (searchInput) {
        searchInput.addEventListener('input', () => {
            if (_todoGanttSearchTimer) clearTimeout(_todoGanttSearchTimer);
            _todoGanttSearchTimer = setTimeout(() => {
                _todoGanttSearchTimer = null;
                const key = searchInput.value;
                if (key === _todoGanttSearch) return;
                _todoGanttSearch = key;
                _todoGanttApplySearch();
            }, 220);
        });
    }
}

/** 画时间轴：日=24 小时刻度；周=周一~周日；月=1~月末 */
function _todoGanttDrawAxis(ctx) {
    const { win, axis, width, xOf } = ctx;
    axis.innerHTML = '';
    axis.style.width = width + 'px';

    const band = document.createElement('div');
    band.className = 'todo-gantt-monthband';
    const month = document.createElement('div');
    month.className = 'todo-gantt-month';
    month.textContent = win.title;
    month.style.width = width + 'px';
    band.appendChild(month);
    axis.appendChild(band);

    const ticks = document.createElement('div');
    ticks.className = 'todo-gantt-ticks';
    const tickList = [];

    if (win.scale === 'day') {
        const pxHour = width / 24;
        const step = pxHour >= 40 ? 1 : (pxHour >= 22 ? 2 : (pxHour >= 12 ? 3 : 6));
        for (let h = 0; h < 24; h += step) {
            tickList.push({ x: (h / 24) * width, label: `${h}:00` });
        }
    } else if (win.scale === 'week') {
        const names = ['周一', '周二', '周三', '周四', '周五', '周六', '周日'];
        for (let i = 0; i < 7; i++) {
            const d = new Date(win.start);
            d.setDate(d.getDate() + i);
            tickList.push({ x: (i / 7) * width, label: `${names[i]} ${d.getMonth() + 1}/${d.getDate()}` });
        }
    } else {
        const days = Math.round((win.end - win.start) / 86400000);
        const pxDay = width / days;
        const step = pxDay >= 44 ? 1 : (pxDay >= 22 ? 2 : (pxDay >= 12 ? 5 : 7));
        for (let i = 0; i < days; i += step) {
            tickList.push({ x: (i / days) * width, label: String(i + 1) });
        }
    }
    ctx.ticks = tickList;

    tickList.forEach((t) => {
        const node = document.createElement('div');
        node.className = 'todo-gantt-tick';
        node.style.left = t.x + 'px';
        node.textContent = t.label;
        ticks.appendChild(node);
    });
    axis.appendChild(ticks);

    const now = new Date();
    if (now >= win.start && now < win.end) {
        const pill = document.createElement('div');
        pill.className = 'todo-gantt-today-pill';
        pill.textContent = '现在';
        pill.style.left = xOf(now) + 'px';
        axis.appendChild(pill);
    }
}

/** 画网格与条形 */
function _todoGanttDrawBars(ctx) {
    const { win, canvas, rows, width, xOf, rowH } = ctx;
    const height = Math.max(rows.length * rowH, ctx.scroll.clientHeight);
    canvas.innerHTML = '';
    canvas.style.width = width + 'px';
    canvas.style.height = height + 'px';

    // 周末底色 + 网格线
    for (let d = new Date(win.start); d < win.end; d.setDate(d.getDate() + 1)) {
        const dayEnd = new Date(d);
        dayEnd.setDate(dayEnd.getDate() + 1);
        const left = xOf(d);
        const right = Math.min(width, xOf(dayEnd));
        if (d.getDay() === 0 || d.getDay() === 6) {
            const w = document.createElement('div');
            w.className = 'todo-gantt-weekend';
            w.style.left = left + 'px';
            w.style.width = Math.max(0, right - left) + 'px';
            canvas.appendChild(w);
        }
        const line = document.createElement('div');
        line.className = 'todo-gantt-gridline';
        line.style.left = left + 'px';
        canvas.appendChild(line);
    }
    if (win.scale === 'day') {
        for (let h = 1; h < 24; h++) {
            const line = document.createElement('div');
            line.className = 'todo-gantt-gridline todo-gantt-hourline';
            line.style.left = (h / 24) * width + 'px';
            canvas.appendChild(line);
        }
    }
    for (let r = 0; r <= rows.length; r++) {
        const rl = document.createElement('div');
        rl.className = 'todo-gantt-rowline';
        rl.style.top = r * rowH + 'px';
        canvas.appendChild(rl);
    }
    const now = new Date();
    if (now >= win.start && now < win.end) {
        const line = document.createElement('div');
        line.className = 'todo-gantt-today-line';
        line.style.left = xOf(now) + 'px';
        canvas.appendChild(line);
    }

    const bindBar = (node, todoE) => {
        node.dataset.eventId = todoE.id;
        node.addEventListener('mouseenter', () => {
            ctx.rowsEl.querySelectorAll('.todo-gantt-row').forEach((r) => {
                r.classList.toggle('todo-gantt-row-sel', r.dataset.id === todoE.id);
            });
            canvas.querySelectorAll(`[data-event-id="${todoE.id}"]`).forEach((n) => n.classList.add('todo-gantt-node-active'));
        });
        node.addEventListener('mouseleave', () => {
            ctx.rowsEl.querySelectorAll('.todo-gantt-row').forEach((r) => r.classList.remove('todo-gantt-row-sel'));
            canvas.querySelectorAll(`[data-event-id="${todoE.id}"]`).forEach((n) => n.classList.remove('todo-gantt-node-active'));
        });
        node.addEventListener('click', () => { _todoGanttHideTip(); todoEditEvent(todoE.id); });
    };

    rows.forEach((row, idx) => {
        const todoE = row.ev;
        const y = idx * rowH + 7;
        const colorKey = TODO_COLORS[todoE.color] ? todoE.color : 'blue';
        const isAgentTask = !!todoE._isAgentTask || todoE.event_type === 'agent_task';

        // 提醒：菱形
        if (_todoGanttIsReminder(todoE) && !todoE.cron) {
            const t = new Date(todoE.start);
            if (t < win.start || t >= win.end) return;
            const x = xOf(t);
            const dia = document.createElement('div');
            dia.className = 'todo-gantt-diamond';
            dia.style.left = (x - 6) + 'px';
            dia.style.top = (y + 4) + 'px';
            dia.style.background = TODO_COLORS[colorKey].monthText;
            bindBar(dia, todoE);
            canvas.appendChild(dia);
            const label = document.createElement('div');
            label.className = 'todo-gantt-diamond-label';
            label.textContent = `${todoE.title}（${_todoGanttFmtHM(t)}）`;
            label.style.left = (x + 12) + 'px';
            label.style.top = y + 'px';
            canvas.appendChild(label);
            return;
        }

        // 重复：窗口内每次发生
        if (todoE.cron) {
            (row.occ || []).forEach((occ) => {
                const s = occ.start < win.start ? win.start : occ.start;
                const e = occ.end > win.end ? win.end : occ.end;
                const left = xOf(s);
                const w = Math.max(3, xOf(e) - left);
                const bar = document.createElement('div');
                bar.className = `todo-gantt-bar todo-month-event todo-${colorKey} todo-cron-event${isAgentTask ? ' todo-agent-task' : ''}`;
                bar.style.left = left + 'px';
                bar.style.top = y + 'px';
                bar.style.width = w + 'px';
                bar.dataset.cronTime = String(occ.start.getTime());
                // 需求：cron 发生条同样显示标题
                const span = document.createElement('span');
                span.textContent = todoE.title;
                bar.appendChild(span);
                bindBar(bar, todoE);
                canvas.appendChild(bar);
            });
            return;
        }

        const s = new Date(todoE.start) < win.start ? win.start : new Date(todoE.start);
        const e = new Date(todoE.end) > win.end ? win.end : new Date(todoE.end);
        const left = xOf(s);
        const w = Math.max(2, xOf(e) - left);
        const bar = document.createElement('div');
        bar.className = `todo-gantt-bar todo-month-event todo-${colorKey}${isAgentTask ? ' todo-agent-task' : ''}`;
        bar.style.left = left + 'px';
        bar.style.top = y + 'px';
        bar.style.width = w + 'px';
        // 需求：每个事件标签都要显示标题（窄条用省略号截断，hover 可看完整 title）
        const span = document.createElement('span');
        span.textContent = todoE.title;
        bar.appendChild(span);
        bindBar(bar, todoE);
        canvas.appendChild(bar);
    });
}

/** 渲染左侧日程行（初次渲染与搜索过滤共用，避免整块重绘导致输入框失焦） */
function _todoGanttRenderRows(ctx) {
    const { rows, rowsEl, canvas } = ctx;
    rowsEl.innerHTML = '';
    if (!rows.length) {
        rowsEl.innerHTML = '<div class="todo-gantt-empty-rows">本时段没有日程</div>';
        return;
    }
    rows.forEach((row) => {
        const todoE = row.ev;
        const el = document.createElement('div');
        el.className = 'todo-gantt-row';
        el.dataset.id = todoE.id;
        el.dataset.eventId = todoE.id;
        const s = new Date(todoE.start);
        const en = new Date(todoE.end);
        const sameDay = s.toDateString() === en.toDateString();
        const timeText = sameDay
            ? `${_todoGanttFmtHM(s)}–${_todoGanttFmtHM(en)}`
            : `${s.getMonth() + 1}/${s.getDate()}–${en.getMonth() + 1}/${en.getDate()}`;
        const isReminder = _todoGanttIsReminder(todoE);
        const isAgentTask = !!todoE._isAgentTask || todoE.event_type === 'agent_task';
        // 行尾：重复/提醒用图标；普通日程保留时间文字
        const icon = isReminder
            ? '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"></path><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"></path></svg>'
            : (todoE.cron
                ? '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m17 2 4 4-4 4"></path><path d="M3 11v-1a4 4 0 0 1 4-4h14"></path><path d="m7 22-4-4 4-4"></path><path d="M21 13v1a4 4 0 0 1-4 4H3"></path></svg>'
                : _todoGanttEscape(timeText));
        const subTitle = isReminder ? `提醒 ${_todoGanttFmtHM(s)}` : (todoE.cron ? '重复日程' : timeText);
        el.className = `todo-gantt-row${isAgentTask ? ' todo-agent-row' : ''}`;
        el.innerHTML = `<span class="todo-gantt-row-dot" style="background:${(TODO_COLORS[todoE.color] || TODO_COLORS.blue).monthText};"></span>
            <span class="todo-gantt-row-name">${_todoGanttEscape(todoE.title)}</span>
            <span class="todo-gantt-row-sub" title="${_todoGanttEscape(isAgentTask ? '定时 Agent' : subTitle)}">${isAgentTask ? '🤖' : icon}</span>`;
        el.addEventListener('click', () => { _todoGanttHideTip(); todoEditEvent(todoE.id); });
        el.addEventListener('mouseenter', () => {
            el.classList.add('todo-gantt-row-sel');
            canvas.querySelectorAll(`[data-event-id="${todoE.id}"]`).forEach((n) => n.classList.add('todo-gantt-node-active'));
        });
        el.addEventListener('mouseleave', () => {
            el.classList.remove('todo-gantt-row-sel');
            canvas.querySelectorAll(`[data-event-id="${todoE.id}"]`).forEach((n) => n.classList.remove('todo-gantt-node-active'));
        });
        rowsEl.appendChild(el);
    });
}

/** 搜索过滤：只更新行与条形，不重建工具栏（输入框保持焦点） */
function _todoGanttApplySearch() {
    const ctx = _todoGanttCtx;
    if (!ctx) return;
    const keyword = _todoGanttSearch.trim().toLowerCase();
    ctx.rows = ctx.allRows.filter((r) => !keyword
        || String(r.ev.title || '').toLowerCase().includes(keyword)
        || String(r.ev.desc || '').toLowerCase().includes(keyword));
    _todoGanttHideTip();
    _todoGanttRenderRows(ctx);
    _todoGanttDrawBars(ctx);
    const rangeEl = todo$('todo-ganttRange');
    if (rangeEl) {
        const countText = keyword
            ? `匹配 ${ctx.rows.length} / 共 ${ctx.allRows.length}`
            : `共 ${ctx.allRows.length}`;
        rangeEl.innerHTML = `范围 <b>${ctx.win.title}</b> · ${countText} 个日程`;
    }
}

// 窗口尺寸变化：重新按宽度铺满当前时段
window.addEventListener('resize', () => {
    if (!_todoGanttOpen) return;
    if (_todoGanttResizeTimer) clearTimeout(_todoGanttResizeTimer);
    _todoGanttResizeTimer = setTimeout(() => {
        _todoGanttResizeTimer = null;
        const host = todo$('todo-ganttMain');
        if (!host || host.style.display === 'none') return;
        todoRenderGantt();
    }, 150);
});
