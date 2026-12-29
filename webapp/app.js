const tg = window.Telegram?.WebApp;
function syncColorScheme() {
  const scheme = tg?.colorScheme || (window.matchMedia?.('(prefers-color-scheme: light)').matches ? 'light' : 'dark');
  document.documentElement.dataset.scheme = scheme;
}
syncColorScheme();
if (tg) {
  tg.ready();
  tg.expand();
  try {
    tg.disableVerticalSwipes?.();
    tg.onEvent?.('themeChanged', syncColorScheme);
  } catch (_) {}
}

const state = {
  chatId: null,
  chatTitle: 'Словобот App',
  isAdmin: false,
  archiveTexts: true,
  profanityFilter: false,
  optedOut: false,
  supportUrl: null,
  dailyBannerDismissed: false,
  modules: {
    stats: true,
    reputation: true,
    quotes: true,
    daily: true,
    challenges: true,
    fun: true,
    miniapp: true,
  },
  activeTab: 'home',
  statsSub: 'overview', // overview | reputation
  playSub: 'quiz', // quiz | games
  moreSub: 'privacy', // privacy | admin
  quizMode: 'daily',
  quizView: 'play', // play | board | settings
  session: null,
  quizStart: null,
  quizAnswering: null,
  quizHinting: null,
  statsPeriod: '30d',
  blobUrls: [],
  viewGen: 0,
  pendingPublish: null,
};

const $title = document.getElementById('chat-title');
const $sub = document.getElementById('chat-sub');
const $tabs = document.getElementById('main-tabs');
const $subTabs = document.getElementById('sub-tabs');
const $content = document.getElementById('content');
const $btnSettings = document.getElementById('btn-settings');
const $toast = document.getElementById('toast');

function el(tag, attrs = {}, children = []) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === 'class') node.className = v;
    else if (k === 'text') node.textContent = v;
    else if (k === 'checked') node.checked = Boolean(v);
    else if (k === 'disabled') node.disabled = Boolean(v);
    else if (k.startsWith('on') && typeof v === 'function') {
      node.addEventListener(k.slice(2).toLowerCase(), v);
    } else if (v !== false && v !== null && v !== undefined) {
      node.setAttribute(k, v === true ? '' : String(v));
    }
  }
  for (const child of children) {
    if (child !== null && child !== undefined) {
      node.appendChild(typeof child === 'string' ? document.createTextNode(child) : child);
    }
  }
  return node;
}

function clear(node) {
  while (node.firstChild) node.removeChild(node.firstChild);
}

function revokeBlobs() {
  for (const u of state.blobUrls) URL.revokeObjectURL(u);
  state.blobUrls = [];
}

let toastTimer = null;
function showToast(msg) {
  $toast.textContent = msg;
  $toast.classList.remove('hidden');
  if (toastTimer) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => $toast.classList.add('hidden'), 2600);
}

function haptic(type, val) {
  try {
    if (type === 'impact') tg?.HapticFeedback?.impactOccurred(val || 'light');
    else tg?.HapticFeedback?.notificationOccurred(val || 'success');
  } catch (_) {}
}

function getInitData() {
  if (tg?.initData) return tg.initData;
  try {
    const hash = window.location.hash.startsWith('#') ? window.location.hash.slice(1) : '';
    const fromHash = new URLSearchParams(hash).get('tgWebAppData');
    if (fromHash) return fromHash;
  } catch (_) {}
  return '';
}

function authHeaders(extra = {}) {
  const initData = getInitData();
  return {
    Authorization: `tma ${initData}`,
    ...extra,
  };
}

async function apiJson(path, opts = {}) {
  const headers = authHeaders(opts.body ? { 'Content-Type': 'application/json' } : {});
  const resp = await fetch(path, {
    method: opts.method || 'GET',
    headers,
    body: opts.body ? JSON.stringify(opts.body) : undefined,
  });
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok) {
    const err = new Error(data.message || 'Ошибка запроса к серверу.');
    err.code = data.error || null;
    err.status = resp.status;
    throw err;
  }
  return data;
}

async function loadAuthImage(url, imgEl, fallbackNode, onReady, onFail) {
  try {
    const resp = await fetch(url, { headers: authHeaders() });
    if (!resp.ok) throw new Error('img');
    const blob = await resp.blob();
    const objUrl = URL.createObjectURL(blob);
    state.blobUrls.push(objUrl);
    imgEl.src = objUrl;
    imgEl.classList.remove('hidden');
    if (fallbackNode) fallbackNode.classList.add('hidden');
    if (onReady) onReady();
  } catch (_) {
    if (fallbackNode) fallbackNode.textContent = 'Не удалось загрузить карточку.';
    if (onFail) onFail();
  }
}

async function bootstrap(startappOverride = null) {
  clear($content);
  $content.appendChild(el('div', { class: 'card muted', text: 'Подключаемся к чату...' }));
  const startapp =
    startappOverride ||
    tg?.initDataUnsafe?.start_param ||
    new URLSearchParams(window.location.search).get('startapp') ||
    '';

  try {
    const qs = startapp ? `?startapp=${encodeURIComponent(startapp)}` : '';
    const data = await apiJson(`/api/v1/bootstrap${qs}`);

    if (Array.isArray(data.chats)) {
      renderChatPicker(data.chats);
      return;
    }

    state.chatId = data.chat_id;
    state.chatTitle = data.chat_title || 'Групповой чат';
    state.isAdmin = Boolean(data.is_admin);
    state.archiveTexts = Boolean(data.archive_texts);
    state.profanityFilter = Boolean(data.quiz_profanity_filter);
    state.optedOut = Boolean(data.quiz_opted_out);
    state.supportUrl = /^https:\/\/t\.me\/[a-zA-Z0-9_]+\?start=support$/.test(data.support_url) ? data.support_url : null;
    if (data.modules) state.modules = data.modules;

    if (data.tab === 'stats') state.activeTab = 'stats';
    else if (data.tab === 'achievements') {
      state.activeTab = 'stats';
      state.statsSub = 'achievements';
    } else if (data.tab === 'quiz' || data.tab === 'play') {
      state.activeTab = 'play';
      state.playSub = data.tab === 'quiz' ? 'quiz' : 'games';
    } else if (data.tab === 'quotes') state.activeTab = 'quotes';
    else if (data.tab === 'admin' && state.isAdmin) {
      state.activeTab = 'more';
      state.moreSub = 'admin';
    } else if (data.tab === 'more' || data.tab === 'admin') {
      state.activeTab = 'more';
      state.moreSub = 'privacy';
    } else state.activeTab = 'home';

    $title.textContent = state.chatTitle;
    $sub.textContent = state.isAdmin ? 'Администратор чата' : 'Участник чата';
    $tabs.classList.remove('hidden');
    $btnSettings.classList.remove('hidden');
    syncTabs();
    renderActiveTab();
  } catch (err) {
    clear($content);
    $content.appendChild(
      el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: 'Не удалось открыть приложение' }),
        el('div', { class: 'muted', text: err.message }),
      ])
    );
  }
}

function renderChatPicker(chats) {
  $title.textContent = 'Выберите чат';
  $sub.textContent = 'Ваши групповые чаты со Словоботом';
  $tabs.classList.add('hidden');
  $subTabs.classList.add('hidden');
  $btnSettings.classList.add('hidden');
  clear($content);

  if (!chats.length) {
    $content.appendChild(
      el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: 'Пока нет доступных чатов' }),
        el('div', {
          class: 'muted',
          text: 'Отправьте /app в любой группе, где добавлен Словобот.',
        }),
      ])
    );
    return;
  }

  const card = el('div', { class: 'card' });
  for (const chat of chats) {
    card.appendChild(
      el(
        'button',
        {
          class: 'btn secondary',
          style: 'margin-bottom:8px;text-align:left',
          text: `💬 ${chat.title}`,
          onClick: () => {
            haptic('impact', 'light');
            bootstrap(chat.startapp);
          },
        },
        []
      )
    );
  }
  $content.appendChild(card);
}

function syncTabs() {
  document.querySelectorAll('.nav-btn').forEach((btn) => {
    const active = btn.dataset.tab === state.activeTab;
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-selected', active ? 'true' : 'false');
  });
}

function setSubTabs(items) {
  clear($subTabs);
  if (!items || !items.length) {
    $subTabs.classList.add('hidden');
    return;
  }
  $subTabs.classList.remove('hidden');
  for (const item of items) {
    $subTabs.appendChild(
      el('button', {
        class: `pill${item.active ? ' active' : ''}`,
        type: 'button',
        text: item.label,
        onClick: item.onClick,
      })
    );
  }
}

function renderActiveTab() {
  ++state.viewGen;
  revokeBlobs();
  closePreviewSheet();
  setSubTabs(null);
  if (state.activeTab === 'home') {
    renderHomeTab();
  } else if (state.activeTab === 'stats') {
    renderStatsHubTab();
  } else if (state.activeTab === 'play') {
    renderPlayHubTab();
  } else if (state.activeTab === 'quotes') {
    renderQuotesTab();
  } else {
    renderMoreTab();
  }
}

// ============================================================================
// TAB 1: GUESS THE QUOTE
// ============================================================================
const QUIZ_MODES = [
  { id: 'daily', label: '🔥 Цитата дня' },
  { id: 'party_all', label: '🎲 Пати' },
  { id: 'party_gold', label: '🏆 Золотой фонд' },
  { id: 'party_fresh', label: '✨ Свежак' },
  { id: 'party_old', label: '🏺 Археология' },
];

function renderQuizTab() {
  clear($content);

  const pills = el('div', { class: 'pills' });
  for (const m of QUIZ_MODES) {
    pills.appendChild(
      el('button', {
        class: `pill${state.quizView === 'play' && state.quizMode === m.id ? ' active' : ''}`,
        text: m.label,
        onClick: () => {
          haptic('impact', 'light');
          if (state.quizView === 'play' && state.session?.finished) state.session = null;
          state.quizMode = m.id;
          state.quizView = 'play';
          renderQuizTab();
        },
      })
    );
  }
  pills.appendChild(
    el('button', {
      class: `pill${state.quizView === 'board' ? ' active' : ''}`,
      text: '🏆 Рейтинг',
      onClick: () => {
        haptic('impact', 'light');
        state.quizView = 'board';
        renderQuizTab();
      },
    })
  );
  $content.appendChild(pills);

  if (state.quizView === 'settings') {
    renderQuizSettings();
  } else if (state.quizView === 'board') {
    renderQuizLeaderboard('day');
  } else if (state.session?.mode === state.quizMode) {
    $content.appendChild(el('div', { id: 'quiz-stage' }));
    renderQuizStage(state.session);
  } else {
    startQuiz(state.quizMode);
  }
}

async function startQuiz(mode) {
  state.session = null;
  const gen = ++state.viewGen;
  const stage = el('div', { id: 'quiz-stage' }, [
    el('div', { class: 'card muted', text: 'Подбираем цитаты чата...' }),
  ]);
  const old = document.getElementById('quiz-stage');
  if (old) old.replaceWith(stage);
  else $content.appendChild(stage);

  // Each Party start creates a round on the server, even if its tab was closed.
  if (state.quizStart?.mode !== mode) {
    state.quizStart = {
      mode,
      request: apiJson('/api/v1/quiz/start', {
        method: 'POST',
        body: { chat_id: state.chatId, mode },
      }),
    };
  }
  const start = state.quizStart;
  try {
    const data = await start.request;
    if (gen !== state.viewGen) return;
    state.session = data;
    renderQuizStage(data);
  } catch (err) {
    if (state.quizStart === start) state.quizStart = null;
    if (gen !== state.viewGen) return;
    clear(stage);
    stage.appendChild(
      el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: 'Пока не хватает цитат' }),
        el('div', { class: 'muted', text: err.message }),
      ])
    );
  } finally {
    if (gen === state.viewGen && state.quizStart === start) state.quizStart = null;
  }
}

function renderQuizStage(sess) {
  const stage = document.getElementById('quiz-stage');
  if (!stage) return;
  revokeBlobs();
  clear(stage);

  if (sess.finished) {
    const card = el('div', { class: 'card' }, [
      el('div', {
        class: 'card-title',
        text: sess.mode === 'daily' ? '🎉 Цитата дня пройдена!' : '🏁 Раунд завершен!',
      }),
      el('div', { class: 'grid-emoji', text: sess.result_grid || '' }),
      el('div', {
        style: 'text-align:center;font-size:20px;font-weight:800;margin-bottom:12px',
        text: `Счет: ${sess.score} очк.`,
      }),
      el('button', {
        class: 'btn',
        text: '📤 Поделиться в чат',
        onClick: () => shareQuizResult(sess.session_id),
      }),
      el('div', { class: 'btn-row' }, [
        el('button', {
          class: 'btn secondary',
          text: '🎲 Сыграть в Пати',
          onClick: () => {
            state.session = null;
            state.quizMode = 'party_all';
            state.quizView = 'play';
            renderQuizTab();
          },
        }),
        el('button', {
          class: 'btn secondary',
          text: '🏆 Рейтинг дня',
          onClick: () => {
            state.quizView = 'board';
            renderQuizTab();
          },
        }),
      ]),
    ]);
    stage.appendChild(card);
    return;
  }

  const isParty = sess.mode !== 'daily';
  const hudRight = isParty
    ? `❤️ ${sess.lives} · ${sess.score} очк.`
    : `🔥 ${sess.streak} · ${sess.score} очк.`;

  const card = el('div', { class: 'card' });
  card.appendChild(
    el('div', { class: 'hud' }, [
      el('span', { text: `Вопрос ${sess.question_index + 1} из ${sess.total_questions}` }),
      el('span', { text: hudRight }),
    ])
  );

  const imgPlaceholder = el('div', { class: 'muted', text: 'Рендерим карточку...' });
  const img = el('img', { class: 'quote-img hidden', alt: 'Цитата чата' });
  const imgWrap = el('div', { class: 'quote-img-wrap' }, [imgPlaceholder, img]);
  card.appendChild(imgWrap);

  const revealSlot = el('div');
  card.appendChild(revealSlot);

  const grid = el('div', { class: 'options-grid' });
  const btnMap = new Map();
  const eliminatedIds = new Set(sess.eliminated_option_ids);
  let answered = false;
  const isQuizVisible = () =>
    state.activeTab === 'play' && state.playSub === 'quiz' && state.quizView === 'play';

  for (const opt of sess.options || []) {
    const btn = el(
      'button',
      {
        class: `opt-btn${eliminatedIds.has(opt.id) ? ' eliminated' : ''}`,
        type: 'button',
        disabled: true,
        onClick: async () => {
          if (answered || state.quizAnswering === sess) return;
          state.quizAnswering = sess;
          answered = true;
          haptic('impact', 'medium');
          btnMap.forEach((b) => (b.disabled = true));
          hintBtn.disabled = true;

          try {
            const res = await apiJson('/api/v1/quiz/answer', {
              method: 'POST',
              body: {
                session_id: sess.session_id,
                question_index: sess.question_index,
                option_id: opt.id,
              },
            });
            if (state.session !== sess) return;
            const updated = {
              ...sess,
              ...res.next_question,
              finished: res.finished,
              score: res.score,
              streak: res.streak,
              lives: res.lives,
              result_grid: res.result_grid,
              eliminated_option_ids: undefined,
            };
            state.session = updated;
            if (!revealSlot.isConnected) {
              if (isQuizVisible()) renderQuizStage(updated);
              return;
            }
            haptic('notification', res.correct ? 'success' : 'error');
            const correctBtn = btnMap.get(res.correct_option_id);
            if (correctBtn) correctBtn.classList.add('correct');
            if (!res.correct) btn.classList.add('wrong');

            const rev = el('div', { class: `reveal ${res.correct ? 'ok' : 'bad'}` }, [
              el('div', {
                style: 'font-weight:700;margin-bottom:4px',
                text: res.correct
                  ? `✅ Верно! +${res.points_earned} очк.`
                  : `❌ Это был ${res.author_name}`,
              }),
              el('div', {
                class: 'muted',
                text: `${res.author_name}${res.message_date ? ` · ${res.message_date}` : ''}`,
              }),
            ]);
            if (res.message_link) {
              rev.appendChild(
                el('button', {
                  class: 'btn secondary',
                  style: 'margin-top:8px;padding:7px 10px;font-size:13px',
                  text: 'К сообщению в чате ↗',
                  onClick: () => tg?.openTelegramLink?.(res.message_link),
                })
              );
            }
            rev.appendChild(
              el('button', {
                class: 'btn',
                style: 'margin-top:8px',
                text: res.finished ? 'Посмотреть итоги ->' : 'Следующая цитата ->',
                onClick: () => renderQuizStage(updated),
              })
            );
            revealSlot.appendChild(rev);
          } catch (err) {
            if (state.session !== sess) return;
            answered = false;
            if (revealSlot.isConnected) {
              btnMap.forEach((b, id) => {
                if (!eliminatedIds.has(id)) b.disabled = false;
              });
              if (!eliminatedIds.size && state.quizHinting !== sess) hintBtn.disabled = false;
            } else if (isQuizVisible()) {
              renderQuizStage(sess);
            }
            showToast(err.message);
          } finally {
            if (state.quizAnswering === sess) state.quizAnswering = null;
          }
        },
      },
      [
        el('span', { class: `avatar c${opt.color_idx}`, text: opt.initials }),
        el('span', { text: opt.name }),
      ]
    );
    btnMap.set(opt.id, btn);
    grid.appendChild(btn);
  }
  card.appendChild(grid);

  const hintBtn = el('button', {
    class: 'btn secondary',
    type: 'button',
    disabled: true,
    text: '💡 Подсказка 50/50 (-35 очк.)',
    onClick: async () => {
      if (state.quizHinting === sess || state.quizAnswering === sess) return;
      state.quizHinting = sess;
      hintBtn.disabled = true;
      haptic('impact', 'light');
      try {
        const res = await apiJson('/api/v1/quiz/hint', {
          method: 'POST',
          body: { session_id: sess.session_id, question_index: sess.question_index },
        });
        if (state.session !== sess) return;
        sess.eliminated_option_ids = res.eliminated_option_ids;
        if (!hintBtn.isConnected && isQuizVisible()) {
          renderQuizStage(sess);
          return;
        }
        for (const id of sess.eliminated_option_ids || []) {
          eliminatedIds.add(id);
          const b = btnMap.get(id);
          if (b) {
            b.disabled = true;
            b.classList.add('eliminated');
          }
        }
        showToast('Убраны 2 лишних варианта (-35 к очкам за этот вопрос).');
      } catch (err) {
        if (state.session !== sess) return;
        if (state.quizAnswering !== sess) {
          if (hintBtn.isConnected) hintBtn.disabled = false;
          else if (isQuizVisible()) renderQuizStage(sess);
        }
        showToast(err.message);
      } finally {
        if (state.quizHinting === sess) state.quizHinting = null;
      }
    },
  });
  card.appendChild(hintBtn);
  stage.appendChild(card);

  const loadCard = () => {
    loadAuthImage(
      sess.card_url,
      img,
      imgPlaceholder,
      () => {
        if (!answered && state.quizAnswering !== sess) {
          btnMap.forEach((b, id) => {
            if (!eliminatedIds.has(id)) b.disabled = false;
          });
          if (!eliminatedIds.size && state.quizHinting !== sess) hintBtn.disabled = false;
        }
      },
      () => {
        const retry = el('button', {
          class: 'btn secondary',
          style: 'margin-top:8px',
          text: '🔄 Повторить загрузку карточки',
          onClick: () => {
            retry.remove();
            imgPlaceholder.textContent = 'Рендерим карточку...';
            loadCard();
          },
        });
        imgWrap.appendChild(retry);
      }
    );
  };
  loadCard();
}

async function shareQuizResult(sessionId) {
  haptic('impact', 'light');
  try {
    const res = await apiJson('/api/v1/quiz/share', {
      method: 'POST',
      body: { session_id: sessionId },
    });
    if (tg?.shareMessage) {
      tg.shareMessage(res.prepared_message_id);
    } else {
      showToast('Карточка готова (откройте в новом клиенте Telegram для shareMessage).');
    }
  } catch (err) {
    showToast(err.message);
  }
}

async function renderQuizLeaderboard(period) {
  const gen = ++state.viewGen;
  const stage = el('div', { id: 'quiz-stage' }, [
    el('div', { class: 'card muted', text: 'Загружаем рейтинг...' }),
  ]);
  const old = document.getElementById('quiz-stage');
  if (old) old.replaceWith(stage);
  else $content.appendChild(stage);

  try {
    const data = await apiJson(
      `/api/v1/quiz/leaderboard?chat_id=${state.chatId}&period=${encodeURIComponent(period)}`
    );
    if (gen !== state.viewGen) return;
    clear(stage);

    const pRow = el('div', { class: 'pills' });
    for (const [id, lbl] of [
      ['day', 'Сегодня'],
      ['week', '7 дней'],
      ['all', 'Все время'],
    ]) {
      pRow.appendChild(
        el('button', {
          class: `pill${period === id ? ' active' : ''}`,
          text: lbl,
          onClick: () => renderQuizLeaderboard(id),
        })
      );
    }
    stage.appendChild(pRow);

    const card = el('div', { class: 'card' }, [
      el('div', {
        class: 'card-title',
        text: `🏆 Лидеры викторины · Ваша серия: ${data.my_streak} дн.`,
      }),
    ]);

    if (!data.rows.length) {
      card.appendChild(el('div', { class: 'muted', text: 'За этот период еще никто не сыграл.' }));
    } else {
      for (const r of data.rows) {
        card.appendChild(
          el('div', { class: 'list-row' }, [
            el('span', { text: `${r.rank}. ${r.name}` }),
            el('span', {
              class: 'muted',
              text: `${r.score} очк. (${r.correct_count}/${r.total_count})${r.result_grid ? ` ${r.result_grid}` : ''}`,
            }),
          ])
        );
      }
    }
    stage.appendChild(card);
  } catch (err) {
    clear(stage);
    stage.appendChild(el('div', { class: 'card muted', text: err.message }));
  }
}

function renderQuizSettings() {
  const stage = el('div', { id: 'quiz-stage' });
  const old = document.getElementById('quiz-stage');
  if (old) old.replaceWith(stage);
  else $content.appendChild(stage);

  const card = el('div', { class: 'card' }, [
    el('div', { class: 'card-title', text: '⚙️ Настройки викторины' }),
  ]);

  const optOutBtn = el('button', {
    class: 'pill',
    text: state.optedOut ? 'Скрыты (включить)' : 'Участвуют (скрыть)',
    onClick: async () => {
      try {
        const res = await apiJson('/api/v1/quiz/optout', {
          method: 'POST',
          body: { chat_id: state.chatId, opted_out: !state.optedOut },
        });
        state.optedOut = res.opted_out;
        optOutBtn.textContent = state.optedOut ? 'Скрыты (включить)' : 'Участвуют (скрыть)';
        showToast(state.optedOut ? 'Ваши цитаты скрыты из игры.' : 'Вы снова в игре!');
      } catch (err) {
        showToast(err.message);
      }
    },
  });
  card.appendChild(
    el('div', { class: 'toggle-row' }, [
      el('div', {}, [
        el('div', { style: 'font-weight:600', text: 'Мои цитаты в игре' }),
        el('div', { class: 'muted', text: 'Можно также переключить командой /quiz_off' }),
      ]),
      optOutBtn,
    ])
  );

  if (state.isAdmin) {
    const profBtn = el('button', {
      class: 'pill',
      text: state.profanityFilter ? 'Вкл' : 'Выкл',
      onClick: async () => {
        try {
          const res = await apiJson('/api/v1/quiz/settings', {
            method: 'POST',
            body: { chat_id: state.chatId, quiz_profanity_filter: !state.profanityFilter },
          });
          state.profanityFilter = res.quiz_profanity_filter;
          profBtn.textContent = state.profanityFilter ? 'Вкл' : 'Выкл';
          showToast('Настройка фильтра мата сохранена.');
        } catch (err) {
          showToast(err.message);
        }
      },
    });
    card.appendChild(
      el('div', { class: 'toggle-row' }, [
        el('div', {}, [
          el('div', { style: 'font-weight:600', text: 'Фильтр мата (админ)' }),
          el('div', { class: 'muted', text: 'Исключать сообщения с матом из вопросов' }),
        ]),
        profBtn,
      ])
    );
  }

  card.appendChild(
    el('button', {
      class: 'btn secondary',
      style: 'margin-top:12px',
      text: '<- Вернуться к игре',
      onClick: () => {
        state.quizView = 'play';
        renderQuizTab();
      },
    })
  );
  stage.appendChild(card);
}

// ============================================================================
// TAB 2: STATS / WRAPPED
// ============================================================================
async function renderStatsTab() {
  clear($content);

  const pills = el('div', { class: 'pills' });
  for (const [id, lbl] of [
    ['today', 'Сегодня'],
    ['7d', '7 дней'],
    ['30d', '30 дней'],
    ['all', 'Все время'],
  ]) {
    pills.appendChild(
      el('button', {
        class: `pill${state.statsPeriod === id ? ' active' : ''}`,
        text: lbl,
        onClick: () => {
          haptic('impact', 'light');
          state.statsPeriod = id;
          renderStatsTab();
        },
      })
    );
  }
  $content.appendChild(pills);

  const body = el('div', {}, [el('div', { class: 'card muted', text: 'Загружаем статистику...' })]);
  $content.appendChild(body);

  const statsApi = async (url) => {
    try {
      return await apiJson(url);
    } catch (e) {
      const msg = `${String((e && e.message) || '')} ${String((e && e.reason) || '')}`;
      if (/отключ|disabled/i.test(msg)) {
        throw new Error('Модуль статистики выключен в настройках чата.');
      }
      throw e;
    }
  };

  try {
    const [overview, heatmap, me] = await Promise.all([
      statsApi(`/api/v1/stats/overview?chat_id=${state.chatId}&period=${state.statsPeriod}`),
      statsApi(`/api/v1/stats/heatmap?chat_id=${state.chatId}`),
      statsApi(`/api/v1/stats/me?chat_id=${state.chatId}`),
    ]);
    clear(body);

    // 1. Personal Card
    if (me.has_data) {
      const meCard = el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: '👤 Ваша карточка чата' }),
      ]);
      const ph = el('div', { class: 'muted', text: 'Собираем PNG-карточку...' });
      const img = el('img', { class: 'quote-img hidden', alt: 'Личная карточка' });
      meCard.appendChild(el('div', { class: 'quote-img-wrap' }, [ph, img]));
      const supportUrl = state.supportUrl;
      if (supportUrl) {
        img.addEventListener('load', () => {
          meCard.appendChild(
            el('button', {
              class: 'btn secondary support',
              type: 'button',
              text: '❤️ Поддержать Словобота',
              onClick: () => {
                if (tg?.openTelegramLink) tg.openTelegramLink(supportUrl);
                else window.open(supportUrl, '_blank', 'noopener,noreferrer');
              },
            })
          );
        }, { once: true });
      }
      loadAuthImage(me.card_url, img, ph);
      meCard.appendChild(
        el('button', {
          class: 'btn',
          type: 'button',
          text: '📤 Настроить и поделиться',
          onClick: () => openMeShareDialog('stats'),
        })
      );
      body.appendChild(meCard);
    }

    // 2. KPI Summary
    const s = overview.summary;
    const kpiCard = el('div', { class: 'card' }, [
      el('div', { class: 'card-title', text: '📊 Сводка чата' }),
      el('div', { class: 'kpi-grid' }, [
        kpiBox(s.total_messages, 'Сообщений'),
        kpiBox(s.stickers, 'Стикеров'),
        kpiBox(s.photos, 'Фото'),
        kpiBox(s.gifs, 'GIF'),
        kpiBox(s.videos, 'Видео'),
        kpiBox(s.voices, 'Голосовых'),
      ]),
    ]);
    body.appendChild(kpiCard);

    // 3. Activity Heatmap (7x24)
    const hmCard = el('div', { class: 'card' }, [
      el('div', { class: 'card-title', text: `🔥 Активность по часам (${heatmap.timezone})` }),
    ]);
    const hmGrid = el('div', { class: 'heatmap' });
    const dayLabels = ['Пн', 'Вт', 'Ср', 'Чт', 'Пт', 'Сб', 'Вс'];
    const maxVal = Math.max(1, heatmap.max || 1);
    for (let d = 0; d < 7; d++) {
      hmGrid.appendChild(el('div', { class: 'hm-lbl', text: dayLabels[d] }));
      for (let h = 0; h < 24; h++) {
        const v = (heatmap.grid?.[d]?.[h] || 0) / maxVal;
        const opacity = v === 0 ? 0.08 : (0.18 + v * 0.82).toFixed(2);
        const cell = el('div', {
          class: 'hm-cell',
          title: `${dayLabels[d]} ${String(h).padStart(2, '0')}:00: ${heatmap.grid?.[d]?.[h] || 0}`,
        });
        cell.style.opacity = opacity;
        hmGrid.appendChild(cell);
      }
    }
    hmCard.appendChild(hmGrid);
    body.appendChild(hmCard);

    // 4. Top Members
    if (overview.top_members?.length) {
      const mCard = el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: '👥 Топ участников' }),
      ]);
      for (const m of overview.top_members) {
        mCard.appendChild(
          el('div', { class: 'list-row' }, [
            el('span', { text: `${m.rank}. ${m.name}` }),
            el('span', { class: 'muted', text: `${m.messages}` }),
          ])
        );
      }
      body.appendChild(mCard);
    }

    // 5. Top Words
    if (overview.top_words?.length) {
      const wCard = el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: '🔤 Частые слова' }),
        el(
          'div',
          { class: 'chips' },
          overview.top_words.map((w) => el('span', { class: 'chip', text: `${w.word} · ${w.count}` }))
        ),
      ]);
      body.appendChild(wCard);
    }

    // 6. Reputation Top
    if (overview.reputation_top?.length) {
      const rCard = el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: '👍 Топ репутации' }),
      ]);
      for (const r of overview.reputation_top) {
        const sign = Number(r.balance) > 0 ? '+' : '';
        rCard.appendChild(
          el('div', { class: 'list-row' }, [
            el('span', { text: `${r.rank}. ${r.name}` }),
            el('span', { class: 'muted', text: `${sign}${r.balance}` }),
          ])
        );
      }
      body.appendChild(rCard);
    }

    // 7. Category Word Rankings (#14)
    const catCard = el('div', { class: 'card' });
    const catList = el('div', { class: 'muted', text: 'Загрузка...' });
    let activeCat = 'slang';
    const loadCat = async (cat) => {
      activeCat = cat;
      clear(catList);
      catList.appendChild(el('div', { class: 'muted', text: 'Загрузка...' }));
      try {
        const res = await apiJson(
          `/api/v1/stats/categories?chat_id=${state.chatId}&category=${encodeURIComponent(cat)}&period=${encodeURIComponent(state.statsPeriod === 'today' ? '7d' : state.statsPeriod)}`
        );
        clear(catList);
        if (state.statsPeriod === 'today') {
          catList.appendChild(
            el('div', {
              class: 'muted',
              text: 'За последние 7 дней (минимальное окно для категорий)',
              style: 'margin-bottom:6px;font-size:12px;',
            })
          );
        }
        if (typeof res.chat_pct === 'number' && (res.total_words ?? 0) > 0) {
          catList.appendChild(
            el('div', {
              class: 'muted',
              text: `По чату: ${res.chat_pct}% (${res.total_swears ?? 0} из ${res.total_words ?? 0} слов)`,
              style: 'margin-bottom:6px;font-size:12px;',
            })
          );
        }
        if (!res.leaders?.length) {
          catList.appendChild(el('div', { class: 'muted', text: 'Пока нет совпадений за период.' }));
        } else {
          for (const row of res.leaders) {
            const metricText =
              typeof row.pct === 'number'
                ? `${row.count} (${row.pct}%${row.tier ? ' · ' + row.tier : ''})`
                : String(row.count);
            catList.appendChild(
              el('div', { class: 'list-row' }, [
                el('span', { text: `${row.rank}. ${row.name}` }),
                el('span', { class: 'muted', text: metricText }),
              ])
            );
          }
        }
      } catch (e) {
        clear(catList);
        catList.appendChild(el('div', { class: 'muted', text: e.message }));
      }
    };
    const catBtns = [
      ['slang', '⚡ Сленг'],
      ['mat', '🤬 Мат'],
      ['toxic', '☣️ Токсик'],
    ].map(([id, label]) =>
      el('button', {
        class: id === activeCat ? 'pill active' : 'pill',
        type: 'button',
        text: label,
        onClick: (ev) => {
          haptic('impact', 'light');
          for (const b of ev.currentTarget.parentElement.children) b.classList.remove('active');
          ev.currentTarget.classList.add('active');
          loadCat(id);
        },
      })
    );
    catCard.appendChild(el('div', { class: 'card-title', text: '🏷 Рейтинги категорий' }));
    catCard.appendChild(el('div', { class: 'pills' }, catBtns));
    catCard.appendChild(catList);
    body.appendChild(catCard);
    loadCat(activeCat);
  } catch (err) {
    clear(body);
    body.appendChild(el('div', { class: 'card muted', text: err.message }));
  }
}

function kpiBox(val, lbl) {
  return el('div', { class: 'kpi' }, [
    el('div', { class: 'kpi-val', text: String(val ?? 0) }),
    el('div', { class: 'kpi-lbl', text: lbl }),
  ]);
}

// ============================================================================
// PREVIEW SHEET (Confirm before publishing to group chat)
// ============================================================================
const $sheet = document.getElementById('preview-sheet');
const $sheetTitle = document.getElementById('sheet-title');
const $sheetBody = document.getElementById('sheet-body');
const $sheetConfirm = document.getElementById('sheet-confirm');
const $sheetCancel = document.getElementById('sheet-cancel');

function openPreviewSheet(title, previewText, onConfirm) {
  state.pendingPublish = onConfirm;
  $sheetTitle.textContent = title;
  $sheetBody.textContent = previewText;
  $sheet.classList.remove('hidden');
  try {
    tg?.BackButton?.show();
  } catch (_) {}
}

function closePreviewSheet() {
  state.pendingPublish = null;
  $sheet.classList.add('hidden');
  try {
    tg?.BackButton?.hide();
  } catch (_) {}
}

$sheetCancel.addEventListener('click', () => {
  haptic('impact', 'light');
  closePreviewSheet();
});

$sheet.addEventListener('click', (e) => {
  if (e.target === $sheet) closePreviewSheet();
});

document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && !$sheet.classList.contains('hidden')) closePreviewSheet();
});

$sheetConfirm.addEventListener('click', async () => {
  const fn = state.pendingPublish;
  if (!fn) return;
  $sheetConfirm.disabled = true;
  $sheetConfirm.textContent = 'Отправка...';
  try {
    await fn();
  } finally {
    $sheetConfirm.disabled = false;
    $sheetConfirm.textContent = 'Опубликовать в чат';
    closePreviewSheet();
  }
});

try {
  tg?.BackButton?.onClick(() => closePreviewSheet());
} catch (_) {}

function formatDurationRu(secs) {
  const s = Math.max(0, Number(secs || 0));
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d > 0) return `${d} дн ${h} ч`;
  if (h > 0) return `${h} ч ${m} мин`;
  return `${m} мин`;
}

function pluralRu(n, one, few, many) {
  const m = n % 10;
  const h = n % 100;
  if (m === 1 && h !== 11) return one;
  if (m >= 2 && m <= 4 && (h < 10 || h >= 20)) return few;
  return many;
}

// ============================================================================
// TAB 1: HOME (Today HUD)
// ============================================================================
async function renderHomeTab() {
  const gen = ++state.viewGen;
  clear($content);
  $content.appendChild(
    el('div', { class: 'hero-hud' }, [
      el('img', { class: 'hero-mascot', src: '/assets/mascot-hero.webp', alt: 'Словобот' }),
      el('div', {}, [
        el('div', { class: 'card-title', text: 'Сводка дня' }),
        el('div', { class: 'muted', text: 'Все события чата, игры и настройки в одном месте.' }),
      ]),
    ])
  );
  const holder = el('div', { class: 'card muted', text: 'Загружаем сводку...' });
  $content.appendChild(holder);

  try {
    const data = await apiJson(`/api/v1/chats/${state.chatId}/today`);
    if (gen !== state.viewGen) return;
    holder.remove();

    const mods = data.modules || null;
    const modOn = (name) => (mods ? !!mods[name] : true);

    const tiles = [];
    if (modOn('daily')) {
      tiles.push(
        hudTile('/assets/badge-daily.webp', 'Игры дня', data.human_today || data.pidor_today ? `${data.human_today ? '👑 ' + data.human_today : ''} ${data.pidor_today ? '🌈 ' + data.pidor_today : ''}`.trim() : 'Еще не разыграны')
      );
    }
    if (modOn('challenges')) {
      tiles.push(hudTile('/assets/badge-crown.webp', 'Корона токсика', data.toxic_holder || 'Свободна'));
      tiles.push(hudTile('/assets/badge-shield.webp', 'Без мата', `Держатся: ${data.active_nomat}`));
    }
    if (modOn('quotes')) {
      tiles.push(hudTile('/assets/badge-quote.webp', 'Стикерпаки', `Паков: ${data.packs_count}`));
    }
    if (tiles.length) {
      $content.appendChild(el('div', { class: 'hud-grid' }, tiles));
    }

    const showStatsCard = modOn('stats');
    const showQuizBtn = modOn('miniapp');
    const showAnekBtn = modOn('fun');
    if (showStatsCard || showQuizBtn || showAnekBtn) {
      const cardBody = [];
      if (showStatsCard) {
        cardBody.push(el('div', { class: 'card-title', text: `📊 Сегодня сообщений: ${data.messages_today}` }));
      }
      const buttons = [];
      if (showQuizBtn) {
        buttons.push(
          el('button', {
            class: 'btn',
            type: 'button',
            text: '🎮 Квиз',
            onClick: () => {
              haptic('impact', 'light');
              state.activeTab = 'play';
              state.playSub = 'quiz';
              syncTabs();
              renderActiveTab();
            },
          })
        );
      }
      if (showAnekBtn) {
        buttons.push(
          el('button', {
            class: 'btn secondary',
            type: 'button',
            text: '😂 Анекдот в чат',
            onClick: () => {
              haptic('impact', 'light');
              openPreviewSheet(
                'Отправить анекдот в чат?',
                'Бот опубликует случайный анекдот в групповой чат с вашей подписью. Если никто не отреагирует, пост удалится через 7 минут.',
                async () => {
                  try {
                    const res = await apiJson(`/api/v1/chats/${state.chatId}/publish`, {
                      method: 'POST',
                      body: { action: 'anek' },
                    });
                    haptic('notify', 'success');
                    showToast(res.message || 'Опубликовано в чат');
                  } catch (e) {
                    showToast(e.message);
                  }
                }
              );
            },
          })
        );
      }
      if (buttons.length) {
        cardBody.push(el('div', { style: `display:grid;grid-template-columns:repeat(${buttons.length},1fr);gap:8px;margin-top:10px` }, buttons));
      }
      $content.appendChild(el('div', { class: 'card' }, cardBody));
    }

    if (mods && !mods.daily && !mods.challenges && !mods.quotes && !mods.stats && !mods.miniapp && !mods.fun) {
      $content.appendChild(
        el('div', { class: 'card muted', text: 'Все дополнительные модули сейчас выключены' })
      );
    }
  } catch (err) {
    if (gen !== state.viewGen) return;
    holder.textContent = err.message;
  }
}

function hudTile(iconSrc, title, val) {
  return el('div', { class: 'hud-tile' }, [
    el('div', { class: 'hud-tile-head' }, [
      el('img', { class: 'hud-badge', src: iconSrc, alt: '' }),
      el('div', { class: 'hud-tile-title', text: title }),
    ]),
    el('div', { class: 'hud-tile-val', text: val }),
  ]);
}

function renderStatsHubTab() {
  const gen = ++state.viewGen;
  setSubTabs([
    {
      label: '📊 Активность',
      active: state.statsSub === 'overview',
      onClick: () => {
        haptic('impact', 'light');
        state.statsSub = 'overview';
        renderStatsHubTab();
      },
    },
    {
      label: '⭐️ Репутация',
      active: state.statsSub === 'reputation',
      onClick: () => {
        haptic('impact', 'light');
        state.statsSub = 'reputation';
        renderStatsHubTab();
      },
    },
    {
      label: '🏆 Достижения',
      active: state.statsSub === 'achievements',
      onClick: () => {
        haptic('impact', 'light');
        state.statsSub = 'achievements';
        renderStatsHubTab();
      },
    },
  ]);
  if (state.statsSub === 'achievements') {
    clear($content);
    renderAchievementsSubTab(gen);
  } else if (state.statsSub === 'reputation') {
    clear($content);
    if (!state.modules.reputation) {
      $content.appendChild(el('div', { class: 'card' }, [emptyBox('Модуль «Репутация» выключен в этом чате.')]));
      return;
    }
    renderReputationSubTab(gen);
  } else {
    if (!state.modules.stats) {
      clear($content);
      $content.appendChild(el('div', { class: 'card' }, [emptyBox('Модуль «Статистика» выключен в этом чате.')]));
      return;
    }
    renderStatsTab();
  }
}

const ACH_GROUPS = {
  stats: 'Статистика',
  quotes: 'Цитаты',
  daily: 'Игры дня',
  reputation: 'Репутация',
  challenges: 'Челленджи',
  mini_app: 'Mini App',
};

const ACH_RARITY_LABELS = {
  common: 'Обычная',
  rare: 'Редкая',
  epic: 'Эпическая',
  legendary: 'Легендарная',
};

async function renderAchievementsSubTab(gen) {
  const card = el('div', { class: 'card muted', text: 'Загружаем достижения...' });
  $content.appendChild(card);
  try {
    const data = await apiJson(`/api/v1/chats/${state.chatId}/achievements`);
    if (gen !== state.viewGen || !card.isConnected) return;
    clear(card);
    card.className = 'card';
    card.appendChild(el('div', { class: 'card-title', text: `🏆 Открыто ${data.unlocked_unique} из ${data.total_catalog}` }));
    if (!data.backfill_completed) {
      card.appendChild(el('div', { class: 'muted', style: 'margin-bottom:10px;font-size:13px', text: 'Идет первичный подсчет истории чата.' }));
    }

    const groups = {};
    for (const item of data.items || []) {
      (groups[item.group] ||= []).push(item);
    }

    for (const [group, label] of Object.entries(ACH_GROUPS)) {
      const items = groups[group];
      if (!items || !items.length) continue;
      const section = el('div', { class: 'card' });
      section.appendChild(el('div', { class: 'card-title', text: label }));
      for (const item of items) {
        const unlocked = item.unlocked_level > 0;
        const secretHidden = item.is_secret && !unlocked;
        const row = el('div', { style: 'display:flex;gap:10px;align-items:flex-start;padding:8px 0;border-top:1px solid var(--line, rgba(128,128,128,0.18))' });
        row.appendChild(el('div', { style: 'font-size:20px;line-height:1.2;width:26px;text-align:center;flex:0 0 26px', text: secretHidden ? '🔒' : item.emoji }));
        const body = el('div', { style: 'flex:1;min-width:0' });
        const levelTxt = unlocked && item.unlocked_level > 1 ? ` ${['I', 'II', 'III'][item.unlocked_level - 1] || item.unlocked_level}` : '';
        body.appendChild(el('div', {
          style: `font-weight:600;${unlocked ? '' : 'opacity:0.78'}`,
          text: secretHidden ? 'Секретное достижение' : `${item.title}${levelTxt}`,
        }));
        body.appendChild(el('div', { class: 'muted', style: 'font-size:12.5px;margin-top:2px', text: item.description || '' }));

        const meta = [];
        if (item.rarity) meta.push(ACH_RARITY_LABELS[item.rarity] || item.rarity);
        if (unlocked) {
          meta.push(item.backfilled
            ? 'получено до v1.13'
            : (item.unlocked_at ? new Date(item.unlocked_at).toLocaleDateString('ru-RU') : ''));
        }
        if (item.chat_percent != null) meta.push(`${Math.round(item.chat_percent)}% чата`);
        const metaStr = meta.filter(Boolean).join(' · ');
        if (metaStr) {
          body.appendChild(el('div', { class: 'muted', style: 'font-size:12px;margin-top:2px', text: metaStr }));
        }

        if (!secretHidden && item.target_value != null && item.target_value > 0) {
          const cur = Math.max(0, Number(item.current_value || 0));
          const pct = Math.min(100, Math.round((cur / item.target_value) * 100));
          const bar = el('div', { style: 'height:5px;border-radius:4px;background:rgba(128,128,128,0.22);overflow:hidden;margin-top:6px' });
          bar.appendChild(el('div', { style: `height:100%;width:${pct}%;background:var(--accent, #6c5ce7)` }));
          body.appendChild(bar);
          body.appendChild(el('div', { class: 'muted', style: 'font-size:11.5px;margin-top:2px', text: `${cur} / ${item.target_value}` }));
        }

        row.appendChild(body);
        section.appendChild(row);
      }
      $content.appendChild(section);
    }

    const muteCard = el('div', { class: 'card' });
    muteCard.appendChild(
      toggleRow('Не анонсировать мои достижения в чате', Boolean(data.muted), async (v) => {
        const res = await apiJson(`/api/v1/chats/${state.chatId}/privacy/achievement-mute`, { method: 'POST', body: { muted: v } });
        showToast(res.achievement_muted ? 'Анонсы достижений скрыты.' : 'Анонсы достижений включены.');
      })
    );
    $content.appendChild(muteCard);
    if (state.modules.stats) {
      $content.appendChild(
        el('button', {
          class: 'btn secondary',
          type: 'button',
          text: '📤 Поделиться достижениями',
          onClick: () => openMeShareDialog('achievements'),
        })
      );
    }
  } catch (err) {
    if (gen !== state.viewGen) return;
    card.textContent = err.message;
  }
}

async function renderReputationSubTab(gen) {
  const card = el('div', { class: 'card muted', text: 'Загружаем рейтинг...' });
  $content.appendChild(card);
  try {
    const data = await apiJson(`/api/v1/chats/${state.chatId}/reputation`);
    if (gen !== state.viewGen || !card.isConnected) return;
    clear(card);
    card.className = 'card';
    card.appendChild(el('div', { class: 'card-title', text: '⭐️ Топ репутации чата' }));
    if (!data.leaders || !data.leaders.length) {
      card.appendChild(emptyBox('Пока никто не оценивал сообщения. Ответьте «+» или 👍 в чате.'));
      return;
    }
    data.leaders.forEach((row, idx) => {
      card.appendChild(
        el('div', { class: 'list-row' }, [
          el('span', { text: `${idx + 1}. ${row.name}` }),
          el('strong', { text: String(row.balance) }),
        ])
      );
    });
  } catch (err) {
    if (gen !== state.viewGen || !card.isConnected) return;
    card.textContent = err.message;
  }
}

function renderDailyJoinBanner() {
  if (!state.modules.daily || state.dailyBannerDismissed) return;
  const gen = state.viewGen;
  const slot = el('div', { id: 'daily-join-banner' });
  $content.insertBefore(slot, $content.firstChild);
  (async () => {
    try {
      const data = await apiJson(`/api/v1/chats/${state.chatId}/games`);
      if (gen !== state.viewGen || !slot.isConnected) return;
      if (
        data.daily_enabled &&
        data.daily_pool_mode === 'reg' &&
        !data.daily_registered &&
        !data.daily_opted_out
      ) {
        const count = data.daily_participants_count || 0;
        let joinBtn;
        slot.appendChild(
          el('div', { class: 'card' }, [
            el('div', { class: 'card-title', text: 'Игры дня в этом чате' }),
            el('div', {
              class: 'muted',
              text: `В пуле: ${count} ${pluralRu(count, 'участник', 'участника', 'участников')}. Присоединяйтесь к розыгрышам «Пидор дня» и «Человек дня».`,
            }),
            el('div', { class: 'btn-row' }, [
              (joinBtn = el('button', {
                class: 'btn',
                type: 'button',
                text: '🙋 Участвовать в 1 клик',
                onClick: async () => {
                  haptic('impact', 'light');
                  joinBtn.disabled = true;
                  try {
                    const res = await requestDailyReg(true, false);
                    if (!res) {
                      joinBtn.disabled = false;
                      return;
                    }
                    showToast(res.daily_registered ? 'Вы добавлены в список!' : 'Вы вышли из списка.');
                    slot.remove();
                  } catch (e) {
                    joinBtn.disabled = false;
                    showToast(e.message);
                  }
                },
              })),
              el('button', {
                class: 'btn secondary',
                type: 'button',
                text: 'Скрыть',
                onClick: () => {
                  state.dailyBannerDismissed = true;
                  slot.remove();
                },
              }),
            ]),
          ])
        );
      }
    } catch (_) {}
  })();
}

function renderPlayHubTab() {
  const gen = ++state.viewGen;
  setSubTabs([
    {
      label: '🎮 Угадай цитату',
      active: state.playSub === 'quiz',
      onClick: () => {
        haptic('impact', 'light');
        state.playSub = 'quiz';
        renderPlayHubTab();
      },
    },
    {
      label: '🎲 Игры дня и челленджи',
      active: state.playSub === 'games',
      onClick: () => {
        haptic('impact', 'light');
        state.playSub = 'games';
        renderPlayHubTab();
      },
    },
  ]);
  if (state.playSub === 'quiz') {
    if (!state.modules.miniapp) {
      clear($content);
      $content.appendChild(
        el('div', { class: 'card' }, [
          emptyBox('Викторина «Угадай цитату» выключена в настройках чата.'),
        ])
      );
      return;
    }
    renderQuizTab();
    renderDailyJoinBanner();
  } else {
    clear($content);
    if (!state.modules.daily && !state.modules.challenges) {
      $content.appendChild(el('div', { class: 'card' }, [emptyBox('Модули игр и челленджей выключены в этом чате.')]));
      return;
    }
    renderGamesSubTab(gen);
  }
}

async function renderGamesSubTab(gen) {
  const box = el('div', { class: 'card muted', text: 'Загружаем игры...' });
  $content.appendChild(box);
  try {
    const data = await apiJson(`/api/v1/chats/${state.chatId}/games`);
    if (gen !== state.viewGen || !box.isConnected) return;
    box.remove();

    $content.appendChild(
      el('div', { class: 'card' }, [
        el('div', { class: 'hud-tile-head', style: 'margin-bottom:10px' }, [
          el('img', { class: 'hud-badge', src: '/assets/badge-daily.webp', alt: 'Игры дня' }),
          el('div', { class: 'card-title', style: 'margin:0', text: 'Игры дня' }),
        ]),
        el('div', { style: 'display:flex;flex-direction:column;gap:8px' }, [
          el('div', {
            class: 'muted',
            style: 'margin-bottom:2px',
            text: `Режим пула: ${data.daily_pool_mode === 'reg' ? 'По регистрации (/reg)' : 'Активные участники'} · Зарегистрировано: ${data.daily_participants_count || 0}`,
          }),
          (() => {
            const regBtn = el('button', {
              class: `btn${data.daily_registered ? ' secondary' : ''}`,
              type: 'button',
              text: data.daily_registered
                ? '✅ Вы участвуете (выйти)'
                : data.daily_opted_out
                  ? '🙋 Вернуться в игры дня'
                  : '🙋 Участвовать в играх дня',
              onClick: async () => {
                haptic('impact', 'light');
                regBtn.disabled = true;
                try {
                  const res = await requestDailyReg(
                    !data.daily_registered,
                    Boolean(data.daily_opted_out)
                  );
                  if (!res) {
                    regBtn.disabled = false;
                    return;
                  }
                  showToast(res.daily_registered ? 'Вы добавлены в список!' : 'Вы вышли из списка.');
                  renderPlayHubTab();
                } catch (e) {
                  regBtn.disabled = false;
                  showToast(e.message);
                }
              },
            });
            return regBtn;
          })(),
          el('div', { style: 'display:grid;grid-template-columns:1fr 1fr;gap:8px' }, [
            el('button', {
              class: 'btn secondary',
              type: 'button',
              text: '👑 Человек дня',
              onClick: () => {
                openPreviewSheet(
                  'Запустить «Человек дня» в чат?',
                  'Бот проведет розыгрыш и опубликует победителя в групповом чате.',
                  async () => {
                    try {
                      const res = await apiJson(`/api/v1/chats/${state.chatId}/publish`, {
                        method: 'POST',
                        body: { action: 'human' },
                      });
                      showToast(res.message);
                      if (res.reason === 'not_enough_players') {
                        state.activeTab = 'play';
                        state.playSub = 'games';
                        syncTabs();
                        renderActiveTab();
                      }
                    } catch (e) {
                      showToast(e.message);
                    }
                  }
                );
              },
            }),
            el('button', {
              class: 'btn secondary',
              type: 'button',
              text: '🌈 Пидор дня',
              onClick: () => {
                openPreviewSheet(
                  'Запустить «Пидор дня» в чат?',
                  'Бот проведет розыгрыш и опубликует победителя в групповом чате.',
                  async () => {
                    try {
                      const res = await apiJson(`/api/v1/chats/${state.chatId}/publish`, {
                        method: 'POST',
                        body: { action: 'pidor' },
                      });
                      showToast(res.message);
                      if (res.reason === 'not_enough_players') {
                        state.activeTab = 'play';
                        state.playSub = 'games';
                        syncTabs();
                        renderActiveTab();
                      }
                    } catch (e) {
                      showToast(e.message);
                    }
                  }
                );
              },
            }),
          ]),
        ]),
      ])
    );

    const nomatCard = el('div', { class: 'card' }, [
      el('div', { class: 'hud-tile-head', style: 'margin-bottom:10px' }, [
        el('img', { class: 'hud-badge', src: '/assets/badge-shield.webp', alt: 'Без мата' }),
        el('div', { class: 'card-title', style: 'margin:0', text: 'Серия «Без мата»' }),
      ]),
      el('button', {
        class: `btn${data.nomat_active ? ' secondary' : ''}`,
        type: 'button',
        disabled: Boolean(data.nomat_active),
        text: data.nomat_active ? '✅ Ваша серия активна' : '🔥 Начать серию «Без мата»',
        onClick: async () => {
          haptic('impact', 'light');
          try {
            await apiJson(`/api/v1/chats/${state.chatId}/games/nomat`, { method: 'POST' });
            showToast('Серия «Без мата» активна!');
            renderPlayHubTab();
          } catch (e) {
            showToast(e.message);
          }
        },
      }),
    ]);
    if (data.nomat_top && data.nomat_top.length) {
      for (const row of data.nomat_top) {
        nomatCard.appendChild(
          el('div', { class: 'list-row' }, [
            el('span', { text: row.name }),
            el('strong', { text: formatDurationRu(row.secs) }),
          ])
        );
      }
    }
    $content.appendChild(nomatCard);
  } catch (err) {
    if (gen !== state.viewGen) return;
    box.textContent = err.message;
  }
}

// ============================================================================
// TAB 4: QUOTES & STICKER PACKS (No archived user messages shown)
// ============================================================================
async function renderQuotesTab() {
  const gen = ++state.viewGen;
  clear($content);
  if (!state.modules.quotes) {
    $content.appendChild(el('div', { class: 'card' }, [emptyBox('Модуль «Цитаты и стикерпаки» выключен в этом чате.')]));
    return;
  }
  const box = el('div', { class: 'card muted', text: 'Загружаем стикерпаки...' });
  $content.appendChild(box);
  try {
    const data = await apiJson(`/api/v1/chats/${state.chatId}/quotes`);
    if (gen !== state.viewGen || !box.isConnected) return;
    box.remove();

    const card = el('div', { class: 'card' }, [
      el('div', { class: 'hud-tile-head', style: 'margin-bottom:10px' }, [
        el('img', { class: 'hud-badge', src: '/assets/badge-quote.webp', alt: '' }),
        el('div', {}, [
          el('div', { class: 'card-title', style: 'margin:0', text: 'Стикерпаки чата' }),
          el('div', { class: 'muted', text: `Всего стикеров: ${data.total_stickers}` }),
        ]),
      ]),
    ]);
    if (!data.packs || !data.packs.length) {
      card.appendChild(emptyBox('У чата пока нет стикерпаков. Ответьте /q на сообщение в чате!'));
    } else {
      for (const pack of data.packs) {
        const safeUrl = typeof pack.url === 'string' && pack.url.startsWith('https://t.me/') ? pack.url : null;
        card.appendChild(
          el('div', { class: 'list-row' }, [
            el('span', { text: `${pack.is_active ? '⭐ ' : ''}${pack.pack_title} (${pack.sticker_count}/120)` }),
            safeUrl
              ? el('button', {
                  class: 'pill',
                  type: 'button',
                  text: 'Открыть ↗',
                  onClick: () => {
                    haptic('impact', 'light');
                    if (tg?.openTelegramLink) tg.openTelegramLink(safeUrl);
                    else window.open(safeUrl, '_blank', 'noopener');
                  },
                })
              : null,
          ])
        );
      }
    }
    $content.appendChild(card);
    $content.appendChild(
      el('div', { class: 'card muted', text: 'Чтобы сделать цитату, ответьте командой /q на любое сообщение прямо в чате.' })
    );
  } catch (err) {
    if (gen !== state.viewGen) return;
    box.textContent = err.message;
  }
}

// ============================================================================
// TAB 5: MORE (Personal Privacy + Full Chat Admin Settings)
// ============================================================================
function renderMoreTab() {
  const gen = ++state.viewGen;
  clear($content);
  const subItems = [
    {
      label: '🔒 Моя приватность',
      active: state.moreSub === 'privacy' || !state.isAdmin,
      onClick: () => {
        haptic('impact', 'light');
        state.moreSub = 'privacy';
        renderMoreTab();
      },
    },
  ];
  if (state.isAdmin) {
    subItems.push({
      label: '⚙️ Админка чата',
      active: state.moreSub === 'admin',
      onClick: () => {
        haptic('impact', 'light');
        state.moreSub = 'admin';
        renderMoreTab();
      },
    });
  }
  setSubTabs(subItems);
  if (state.moreSub === 'admin' && state.isAdmin) {
    renderAdminSettingsSubTab(gen);
  } else {
    renderPrivacySubTab(gen);
  }
}

async function renderPrivacySubTab(gen) {
  const card = el('div', { class: 'card muted', text: 'Загружаем настройки приватности...' });
  $content.appendChild(card);
  try {
    const data = await apiJson(`/api/v1/chats/${state.chatId}/privacy`);
    if (gen !== state.viewGen || !card.isConnected) return;
    clear(card);
    card.className = 'card';
    card.appendChild(el('div', { class: 'card-title', text: '🔒 Ваши данные в этом чате' }));
    card.appendChild(
      el('div', {
        class: 'muted',
        style: 'margin-bottom:12px',
        text: `Архив текстов в чате: ${data.archive_texts ? 'включен' : 'выключен'}. Сохранено ваших текстов: ${data.archived_text_messages}.`,
      })
    );
    card.appendChild(
      toggleRow('Не использовать мои цитаты в викторине', data.quiz_opted_out, async () => {
        const res = await apiJson(`/api/v1/chats/${state.chatId}/privacy/quiz-opt-out`, { method: 'POST' });
        state.optedOut = Boolean(res.quiz_opted_out);
        showToast(state.optedOut ? 'Ваши цитаты скрыты из викторины.' : 'Ваши цитаты снова участвуют.');
      })
    );
    card.appendChild(
      toggleRow('Не анонсировать мои достижения в чате', Boolean(data.achievement_muted), async (v) => {
        const res = await apiJson(`/api/v1/chats/${state.chatId}/privacy/achievement-mute`, { method: 'POST', body: { muted: v } });
        showToast(res.achievement_muted ? 'Анонсы достижений скрыты.' : 'Анонсы достижений включены.');
      })
    );
    card.appendChild(
      el('button', {
        class: 'btn secondary',
        type: 'button',
        style: 'margin-top:12px;color:var(--bad)',
        text: '🗑 Удалить все мои тексты из архива (/forget_me)',
        onClick: () => {
          const doForget = async () => {
            try {
              const res = await apiJson(`/api/v1/chats/${state.chatId}/privacy/forget-me`, { method: 'POST' });
              haptic('notify', 'success');
              showToast(`Обезличено сообщений: ${res.redacted}`);
              renderMoreTab();
            } catch (e) {
              showToast(e.message);
            }
          };
          if (tg?.showConfirm) {
            tg.showConfirm('Удалить все ваши сохраненные тексты в этом чате?', (ok) => {
              if (ok) doForget();
            });
          } else if (window.confirm('Удалить все ваши сохраненные тексты в этом чате?')) {
            doForget();
          }
        },
      })
    );
    $content.appendChild(
      el('div', { class: 'card muted' }, [
        el('div', { style: 'font-size:13px;line-height:1.45' }, [
          document.createTextNode('Оригинальная идея Словобота и большинства его механик принадлежит '),
          el('a', {
            href: 'https://github.com/LuckyCoders',
            target: '_blank',
            rel: 'noopener noreferrer',
            text: 'LuckyCoders',
          }),
          document.createTextNode('.'),
        ]),
      ])
    );
  } catch (err) {
    if (gen !== state.viewGen) return;
    card.textContent = err.message;
  }
}

// ============================================================================
// ADMIN HUB: shared controls
// ============================================================================
const FIELD_STYLE =
  'width:100%;box-sizing:border-box;padding:8px;border-radius:8px;background:var(--card-bg, rgba(128,128,128,0.12));color:inherit;border:1px solid var(--line, rgba(128,128,128,0.25))';
const SECTION_STYLE =
  'padding-top:10px;border-top:1px solid var(--line, rgba(128,128,128,0.18));margin-top:6px';
const FIELD_LABEL_STYLE = 'font-size:14px;font-weight:500;margin-bottom:6px';
const WARN_STYLE = 'font-size:12.5px;line-height:1.4;margin-top:6px;color:var(--warn, #e67e22)';
const CHIP_X_STYLE =
  'border:0;background:none;color:inherit;cursor:pointer;padding:0 0 0 6px;font-size:12px;opacity:0.7';
const SAVE_FAILED = 'Не удалось сохранить.';
const REJOIN_PROMPT = 'Вы ранее вышли из игр дня (/unreg). Вернуться в участие?';

const ADMIN_TIMEZONES = [
  ['Europe/Kaliningrad', 'Калининград (UTC+2)'],
  ['Europe/Moscow', 'Москва (UTC+3)'],
  ['Europe/Minsk', 'Минск (UTC+3)'],
  ['Europe/Samara', 'Самара (UTC+4)'],
  ['Asia/Yekaterinburg', 'Екатеринбург (UTC+5)'],
  ['Asia/Omsk', 'Омск (UTC+6)'],
  ['Asia/Novosibirsk', 'Новосибирск (UTC+7)'],
  ['Asia/Krasnoyarsk', 'Красноярск (UTC+7)'],
  ['Asia/Irkutsk', 'Иркутск (UTC+8)'],
  ['Asia/Yakutsk', 'Якутск (UTC+9)'],
  ['Asia/Vladivostok', 'Владивосток (UTC+10)'],
  ['Asia/Magadan', 'Магадан (UTC+11)'],
  ['Asia/Kamchatka', 'Камчатка (UTC+12)'],
  ['Asia/Almaty', 'Алматы'],
  ['Asia/Tashkent', 'Ташкент'],
  ['Asia/Tbilisi', 'Тбилиси'],
  ['Asia/Yerevan', 'Ереван'],
  ['Asia/Baku', 'Баку'],
  ['Europe/Berlin', 'Берлин'],
  ['Europe/London', 'Лондон'],
  ['UTC', 'UTC'],
];

const REP_TRIGGER_GROUPS = [
  { key: 'plus_words', title: 'Слова за плюс', isEmoji: false, delta: 1 },
  { key: 'minus_words', title: 'Слова за минус', isEmoji: false, delta: -1 },
  { key: 'plus_emojis', title: 'Эмодзи за плюс', isEmoji: true, delta: 1 },
  { key: 'minus_emojis', title: 'Эмодзи за минус', isEmoji: true, delta: -1 },
];

// Telegram's showConfirm is callback-based and throws on old clients or when a popup is open.
function confirmAction(message) {
  return new Promise((resolve) => {
    if (typeof tg?.showConfirm === 'function') {
      try {
        tg.showConfirm(message, (ok) => resolve(Boolean(ok)));
        return;
      } catch (_) {}
    }
    resolve(window.confirm(message));
  });
}

function cancelledError() {
  const err = new Error('cancelled');
  err.cancelled = true;
  return err;
}

// REG-1: rejoining after /unreg needs explicit consent. Returns null when the user declines.
async function requestDailyReg(registered, knownOptedOut) {
  const url = `/api/v1/chats/${state.chatId}/games/reg`;
  const rejoin = async () => {
    if (!(await confirmAction(REJOIN_PROMPT))) return null;
    return apiJson(url, { method: 'POST', body: { registered: true, confirm_rejoin: true } });
  };
  if (registered && knownOptedOut) return rejoin();
  try {
    return await apiJson(url, { method: 'POST', body: { registered } });
  } catch (err) {
    if (err.code !== 'opted_out_confirm_required') throw err;
    return rejoin();
  }
}

function splitWords(raw) {
  return raw
    .split(',')
    .map((part) => part.trim())
    .filter(Boolean);
}

function splitEmojis(raw) {
  const parts = raw.split(/[\s,;]+/).filter(Boolean);
  if (typeof Intl === 'undefined' || typeof Intl.Segmenter !== 'function') return parts;
  const segmenter = new Intl.Segmenter(undefined, { granularity: 'grapheme' });
  return parts.flatMap((part) => Array.from(segmenter.segment(part), (x) => x.segment));
}

function fieldBlock(label, control, hint = null) {
  return el('div', { style: SECTION_STYLE }, [
    el('div', { style: FIELD_LABEL_STYLE, text: label }),
    control,
    hint ? el('div', { class: 'muted', style: 'font-size:12px;margin-top:4px', text: hint }) : null,
  ]);
}

// Pills for numeric presets. A current value outside the presets gets its own selected pill.
function presetPills(options, current, onSave, customLabel) {
  const row = el('div', { class: 'pills' });
  const all = options.some(([value]) => value === current)
    ? options
    : [...options, [current, customLabel(current)]];
  let active = current;
  const buttons = [];
  const sync = () => {
    for (const [value, btn] of buttons) btn.classList.toggle('active', value === active);
  };
  for (const [value, label] of all) {
    const btn = el('button', {
      class: 'pill',
      type: 'button',
      text: label,
      onClick: async () => {
        if (value === active) return;
        for (const [, b] of buttons) b.disabled = true;
        haptic('impact', 'light');
        try {
          await onSave(value);
          active = value;
          sync();
        } catch (err) {
          showToast(err?.message || SAVE_FAILED);
        } finally {
          for (const [, b] of buttons) b.disabled = false;
        }
      },
    });
    buttons.push([value, btn]);
    row.appendChild(btn);
  }
  sync();
  return row;
}

// Select that keeps an unknown current value as an extra option and reverts on failure.
function selectControl(options, current, onSave) {
  const sel = el('select', { style: FIELD_STYLE });
  const hasCurrent = current !== null && current !== undefined && current !== '';
  const known = options.some(([value]) => String(value) === String(current));
  const all = known || !hasCurrent ? options : [...options, [current, String(current)]];
  for (const [value, label] of all) {
    sel.appendChild(el('option', { value: String(value), text: label }));
  }
  let prev = hasCurrent ? String(current) : '';
  sel.value = prev;
  sel.addEventListener('change', async () => {
    const next = sel.value;
    sel.disabled = true;
    haptic('impact', 'light');
    try {
      await onSave(next);
      prev = next;
    } catch (err) {
      sel.value = prev;
      showToast(err?.message || SAVE_FAILED);
    } finally {
      sel.disabled = false;
    }
  });
  return sel;
}

function numberControl(current, min, max, onSave) {
  let prev = Number(current);
  const input = el('input', {
    type: 'number',
    inputmode: 'numeric',
    min,
    max,
    step: 1,
    style: FIELD_STYLE,
    value: prev,
  });
  input.addEventListener('change', async () => {
    const raw = input.value.trim();
    const next = Number(raw);
    if (!raw || !Number.isInteger(next) || next < min || next > max) {
      input.value = String(prev);
      showToast(`Допустимо от ${min} до ${max}.`);
      return;
    }
    if (next === prev) return;
    input.disabled = true;
    try {
      await onSave(next);
      prev = next;
    } catch (err) {
      input.value = String(prev);
      showToast(err?.message || SAVE_FAILED);
    } finally {
      input.disabled = false;
    }
  });
  return input;
}

function textControl(current, maxLength, onSave) {
  let prev = String(current ?? '');
  const input = el('input', {
    type: 'text',
    maxlength: maxLength,
    autocomplete: 'off',
    style: FIELD_STYLE,
    value: prev,
  });
  input.addEventListener('change', async () => {
    const next = input.value.trim();
    if (!next || next === prev) {
      input.value = prev;
      return;
    }
    input.disabled = true;
    try {
      await onSave(next);
      prev = next;
      input.value = next;
    } catch (err) {
      input.value = prev;
      showToast(err?.message || SAVE_FAILED);
    } finally {
      input.disabled = false;
    }
  });
  return input;
}

// Chips with a remove cross plus a batch input. onAdd/onRemove resolve to the fresh list.
function chipEditor(title, items, opts) {
  const chips = el('div', { class: 'chips' });
  const input = el('input', {
    type: 'text',
    placeholder: opts.placeholder,
    maxlength: 600,
    autocomplete: 'off',
    autocapitalize: 'off',
    style: `${FIELD_STYLE};margin-top:8px`,
  });
  const addBtn = el('button', {
    class: 'btn secondary',
    type: 'button',
    style: 'margin-top:6px',
    text: 'Добавить',
  });
  let busy = false;
  const render = (list) => {
    clear(chips);
    if (!list.length) {
      chips.appendChild(el('span', { class: 'muted', text: 'Пусто' }));
      return;
    }
    for (const item of list) {
      chips.appendChild(
        el('span', { class: 'chip' }, [
          item,
          el('button', {
            type: 'button',
            'aria-label': `Убрать ${item}`,
            style: CHIP_X_STYLE,
            text: '✕',
            onClick: () => run(() => opts.onRemove(item)),
          }),
        ])
      );
    }
  };
  const run = async (fn) => {
    if (busy) return;
    busy = true;
    addBtn.disabled = true;
    haptic('impact', 'light');
    try {
      render(await fn());
    } catch (err) {
      showToast(err?.message || SAVE_FAILED);
    } finally {
      busy = false;
      addBtn.disabled = false;
    }
  };
  const submit = () => {
    const parts = opts.split(input.value);
    if (!parts.length) return;
    if (parts.length > opts.limit) {
      showToast(`Не больше ${opts.limit} за один раз.`);
      return;
    }
    run(async () => {
      const list = await opts.onAdd(parts);
      input.value = '';
      return list;
    });
  };
  addBtn.addEventListener('click', submit);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      submit();
    }
  });
  render(items);
  const node = el('div', { style: SECTION_STYLE }, [
    el('div', { style: FIELD_LABEL_STYLE, text: title }),
    chips,
    input,
    addBtn,
  ]);
  return { node, render };
}

async function renderAdminSettingsSubTab(gen) {
  const loading = el('div', { class: 'card muted', text: 'Загружаем настройки чата...' });
  $content.appendChild(loading);
  let s;
  try {
    s = await apiJson(`/api/v1/chats/${state.chatId}/admin/settings`);
  } catch (err) {
    if (gen === state.viewGen && loading.isConnected) loading.textContent = err.message;
    return;
  }
  if (gen !== state.viewGen || !loading.isConnected) return;
  loading.remove();

  const send = async (path, method, body) => {
    try {
      const res = await apiJson(`/api/v1/chats/${state.chatId}/admin/${path}`, { method, body });
      haptic('notify', 'success');
      showToast('Сохранено');
      return res;
    } catch (err) {
      // The server re-checks admin rights on every write: a demoted admin drops to privacy.
      if (err.code === 'admin_only') {
        state.isAdmin = false;
        state.moreSub = 'privacy';
        $sub.textContent = 'Участник чата';
        if (gen === state.viewGen && state.activeTab === 'more') renderMoreTab();
      }
      throw err;
    }
  };

  // 1. Bot permissions banner (F04)
  const permSlot = el('div');
  const syncPermBanner = () => {
    clear(permSlot);
    const p = s.bot_permissions;
    if (!p || !p.probed) return;
    const lines = [];
    if (!p.is_admin && p.can_read_all_messages === false) {
      lines.push(
        'Дайте боту права администратора, иначе из-за Group Privacy он не видит обычные сообщения.'
      );
    }
    if (
      p.can_delete_messages === false &&
      (Number(s.auto_cleanup_secs) > 0 || s.delete_trigger_commands)
    ) {
      lines.push(
        'У бота нет права удалять сообщения: автоочистка и удаление команд не сработают. Выдайте право «Удаление сообщений».'
      );
    }
    if (!lines.length) return;
    permSlot.appendChild(
      el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: '⚠️ Права бота' }),
        ...lines.map((text) => el('div', { style: WARN_STYLE, text })),
      ])
    );
  };

  const savePatch = async (patch, moduleKey = null) => {
    await send('settings', 'PATCH', patch);
    for (const [key, value] of Object.entries(patch)) {
      if (key in s) s[key] = value;
    }
    if (moduleKey) state.modules[moduleKey] = Boolean(patch[`module_${moduleKey}`]);
    syncPermBanner();
  };

  $content.appendChild(permSlot);
  syncPermBanner();

  // 2. Modules
  $content.appendChild(
    el('div', { class: 'card' }, [
      el('div', { class: 'card-title', text: '🧩 Модули чата' }),
      toggleRow('Статистика', s.module_stats, (v) => savePatch({ module_stats: v }, 'stats')),
      toggleRow('Репутация и теги', s.module_reputation, (v) => savePatch({ module_reputation: v }, 'reputation')),
      toggleRow('Цитаты и стикерпаки', s.module_quotes, (v) => savePatch({ module_quotes: v }, 'quotes')),
      toggleRow('Игры дня', s.module_daily, (v) => savePatch({ module_daily: v }, 'daily')),
      toggleRow('Челленджи (Токсик, Без мата, Табу)', s.module_challenges, (v) => savePatch({ module_challenges: v }, 'challenges')),
      toggleRow('Анекдоты и мемы', s.module_fun, (v) => savePatch({ module_fun: v }, 'fun')),
      toggleRow('Викторина «Угадай цитату»', s.module_miniapp, (v) => savePatch({ module_miniapp: v }, 'miniapp')),
    ])
  );

  // 3. Cleanup, summaries, privacy
  const cleanupPresets = [
    [0, 'Выкл'],
    [30, '30с'],
    [60, '60с'],
    [120, '120с'],
    [300, '300с'],
  ];
  const cooldownPresets = [
    [0, 'Выкл'],
    [5, '5с'],
    [15, '15с'],
    [30, '30с'],
    [60, '60с'],
  ];
  const cleanupSecs = Number(s.auto_cleanup_secs) || 0;
  const cleanupIsCustom = !cleanupPresets.some(([value]) => value === cleanupSecs);
  const secsLabel = (value) => `${value}с`;

  const deliveryWarn = el('div', {
    class: 'muted',
    style: `${WARN_STYLE};display:none`,
    text: 'Итоги дня выключены: анонсы достижений в 21:55 доставляться не будут.',
  });
  const syncDeliveryWarn = () => {
    const show = s.achievement_delivery === 'summary' && !s.daily_summary_enabled;
    deliveryWarn.style.display = show ? 'block' : 'none';
  };

  const cleanCard = el('div', { class: 'card' }, [
    el('div', { class: 'card-title', text: '🧹 Очистка, сводки и приватность' }),
    el('div', { style: FIELD_LABEL_STYLE, text: 'Автоудаление ответов бота' }),
    presetPills(cleanupPresets, cleanupSecs, (v) => savePatch({ auto_cleanup_secs: v }), secsLabel),
    cleanupIsCustom
      ? el('div', {
          class: 'muted',
          style: 'font-size:12px;margin-top:4px',
          text: 'Нестандартное значение задано командой /cleanup.',
        })
      : null,
    toggleRow('Удалять команды-триггеры (+20с)', s.delete_trigger_commands, (v) =>
      savePatch({ delete_trigger_commands: v })
    ),
    fieldBlock(
      'Общий кулдаун команд',
      presetPills(
        cooldownPresets,
        Number(s.global_cooldown_secs) || 0,
        (v) => savePatch({ global_cooldown_secs: v }),
        secsLabel
      )
    ),
    toggleRow('Архив текстов сообщений', s.archive_texts, async (v) => {
      await savePatch({ archive_texts: v });
      state.archiveTexts = v;
    }),
    toggleRow('Удалять архив при выходе бота из чата', s.delete_archive_on_leave, async (v) => {
      if (
        v &&
        !(await confirmAction(
          'При выходе бота из чата весь архив текстов будет удален без возможности восстановления. Включить?'
        ))
      ) {
        throw cancelledError();
      }
      await savePatch({ delete_archive_on_leave: v });
    }),
  ]);

  const purgeBtn = el('button', {
    class: 'btn secondary',
    type: 'button',
    style: 'margin-top:10px;color:var(--bad)',
    text: '🗑 Очистить архив текстов',
    onClick: async () => {
      const ok = await confirmAction(
        'Удалить все сохраненные тексты сообщений этого чата? Действие необратимо.'
      );
      if (!ok) return;
      purgeBtn.disabled = true;
      try {
        const res = await send('purge-archive', 'POST', { confirm: true });
        showToast(`Обезличено сообщений: ${res.redacted}`);
      } catch (err) {
        showToast(err?.message || SAVE_FAILED);
      } finally {
        purgeBtn.disabled = false;
      }
    },
  });
  cleanCard.appendChild(purgeBtn);

  if (s.home_thread_id !== null && s.home_thread_id !== undefined) {
    const resetBtn = el('button', {
      class: 'pill',
      type: 'button',
      text: 'Сбросить',
      onClick: async () => {
        resetBtn.disabled = true;
        try {
          await savePatch({ reset_home_thread: true });
          s.home_thread_id = null;
          homeRow.remove();
        } catch (err) {
          resetBtn.disabled = false;
          showToast(err?.message || SAVE_FAILED);
        }
      },
    });
    const homeRow = el('div', { class: 'toggle-row' }, [
      el('span', { text: `Домашняя тема бота: #${s.home_thread_id}` }),
      resetBtn,
    ]);
    cleanCard.appendChild(homeRow);
  }

  cleanCard.appendChild(
    toggleRow('Итоги дня в 21:55', s.daily_summary_enabled, async (v) => {
      await savePatch({ daily_summary_enabled: v });
      syncDeliveryWarn();
    })
  );
  cleanCard.appendChild(
    toggleRow('Ремарки Словобота в итогах дня', !!s.daily_summary_remarks_enabled, async (v) => {
      await savePatch({ daily_summary_remarks_enabled: v });
    })
  );
  const deliveryBlock = fieldBlock(
    '🏆 Анонсы достижений',
    selectControl(
      [
        ['summary', 'В итогах дня (21:55)'],
        ['rare', 'Отдельный пост (эпик и выше)'],
        ['off', 'Выключены'],
      ],
      s.achievement_delivery || 'summary',
      async (v) => {
        await savePatch({ achievement_delivery: v });
        syncDeliveryWarn();
      }
    )
  );
  deliveryBlock.appendChild(deliveryWarn);
  cleanCard.appendChild(deliveryBlock);
  cleanCard.appendChild(
    toggleRow('Недельный дайджест (вс 20:00)', s.weekly_digest_enabled, (v) =>
      savePatch({ weekly_digest_enabled: v })
    )
  );
  cleanCard.appendChild(
    toggleRow('Недельный мат-квиз', s.mat_weekly_quiz_enabled, (v) =>
      savePatch({ mat_weekly_quiz_enabled: v })
    )
  );
  cleanCard.appendChild(
    toggleRow('Уведомления о релизах', s.release_notifications, (v) =>
      savePatch({ release_notifications: v })
    )
  );
  syncDeliveryWarn();
  $content.appendChild(cleanCard);

  // 4. Daily games
  if (s.daily_settings) {
    const d = s.daily_settings;
    const saveDaily = async (patch) => {
      const res = await send('daily', 'PATCH', patch);
      if (res.daily_settings) Object.assign(d, res.daily_settings);
    };
    const hours = Array.from({ length: 24 }, (_, h) => [h, `${String(h).padStart(2, '0')}:00`]);
    $content.appendChild(
      el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: '🎲 Игры дня' }),
        toggleRow('Пидор дня', d.pidor_enabled, (v) => saveDaily({ pidor_enabled: v })),
        toggleRow('Человек дня', d.human_enabled, (v) => saveDaily({ human_enabled: v })),
        toggleRow('Стикер-значок победителя', d.sticker_enabled, (v) => saveDaily({ sticker_enabled: v })),
        fieldBlock(
          'Пул участников',
          selectControl(
            [
              ['reg', 'По регистрации (/reg)'],
              ['active', 'Активные участники'],
            ],
            d.pool_mode,
            (v) => saveDaily({ pool_mode: v })
          )
        ),
        fieldBlock(
          'Окно активности, дней (от 1 до 365)',
          numberControl(d.active_days, 1, 365, (v) => saveDaily({ active_days: v })),
          'Учитывается в режиме «Активные участники».'
        ),
        toggleRow('Авторозыгрыш', s.daily_autodraw_enabled, (v) => savePatch({ daily_autodraw_enabled: v })),
        fieldBlock(
          'Час авторозыгрыша',
          selectControl(hours, s.daily_autodraw_hour, (v) => savePatch({ daily_autodraw_hour: Number(v) })),
          'По часовому поясу чата.'
        ),
        fieldBlock(
          'Часовой пояс',
          selectControl(ADMIN_TIMEZONES, d.timezone, (v) => saveDaily({ timezone: v }))
        ),
      ])
    );
  }

  // 5. Quotes
  if (s.quote_settings) {
    const q = s.quote_settings;
    const qo = s.quote_options || {};
    const saveQuotes = async (patch) => {
      const res = await send('quotes', 'PATCH', patch);
      if (res.quote_settings) Object.assign(q, res.quote_settings);
    };
    const quoteOptionLabels = {
      webp: 'Стикер WebP',
      img: 'Картинка PNG',
      glass: 'Стекло',
      classic: 'Классика',
      aurora: 'Аврора',
      mesh: 'Градиент',
      doodle: 'Узор',
      framed: 'С рамкой контекста',
      plain: 'Без рамки',
      off: 'Только целиком',
    };
    const quoteSelect = (key, label) =>
      fieldBlock(
        label,
        selectControl(
          (qo[key] || []).map((value) => [value, quoteOptionLabels[value] || value]),
          q[key],
          (v) => saveQuotes({ [key]: v })
        )
      );
    const quoteResetBtn = el('button', {
      class: 'btn secondary',
      type: 'button',
      style: 'margin-top:10px',
      text: 'Сбросить настройки цитат',
      onClick: async () => {
        if (!(await confirmAction('Сбросить настройки цитат к значениям по умолчанию?'))) return;
        quoteResetBtn.disabled = true;
        try {
          await send('quotes', 'PATCH', { reset: true });
          if (gen === state.viewGen && state.activeTab === 'more') renderMoreTab();
        } catch (err) {
          quoteResetBtn.disabled = false;
          showToast(err?.message || SAVE_FAILED);
        }
      },
    });
    $content.appendChild(
      el('div', { class: 'card' }, [
        el('div', { class: 'card-title', text: '💬 Цитаты' }),
        toggleRow('Показывать ответ (реплай)', q.include_reply, (v) => saveQuotes({ include_reply: v })),
        toggleRow('Показывать медиа', q.include_media, (v) => saveQuotes({ include_media: v })),
        toggleRow('Умная обрезка', q.smart_crop, (v) => saveQuotes({ smart_crop: v })),
        toggleRow('Значок роли', q.show_role_badge, (v) => saveQuotes({ show_role_badge: v })),
        toggleRow('Значок темы', q.show_topic_badge, (v) => saveQuotes({ show_topic_badge: v })),
        quoteSelect('output_format', 'Формат'),
        quoteSelect('bubble_style', 'Стиль пузыря'),
        quoteSelect('backdrop_style', 'Фон'),
        quoteSelect('partial_quote_mode', 'Частичная цитата'),
        fieldBlock(
          'Эмодзи стикера',
          textControl(q.sticker_emoji, 16, (v) => saveQuotes({ sticker_emoji: v }))
        ),
        quoteResetBtn,
      ])
    );
  }

  // 6. Reputation and tag votes
  const repCard = el('div', { class: 'card' }, [
    el('div', { class: 'card-title', text: '⭐️ Репутация и голосования за теги' }),
    toggleRow('Уведомления репутации', s.rating_enabled, (v) => savePatch({ rating_enabled: v })),
    toggleRow('Голосования за теги', s.tag_votes_enabled, (v) => savePatch({ tag_votes_enabled: v })),
    fieldBlock(
      'Кворум голосования (от 2 до 10)',
      numberControl(s.tag_vote_quorum, 2, 10, (v) => savePatch({ tag_vote_quorum: v }))
    ),
    fieldBlock(
      'Длительность голосования, мин (от 5 до 120)',
      numberControl(s.tag_vote_duration_mins, 5, 120, (v) => savePatch({ tag_vote_duration_mins: v }))
    ),
  ]);
  if (s.rep_triggers) {
    const editors = [];
    for (const group of REP_TRIGGER_GROUPS) {
      const post = async (op, items) => {
        const res = await send('rep-triggers', 'POST', {
          is_emoji: group.isEmoji,
          delta: group.delta,
          op,
          items,
        });
        if (res.rep_triggers) s.rep_triggers = res.rep_triggers;
        return s.rep_triggers[group.key] || [];
      };
      const editor = chipEditor(group.title, s.rep_triggers[group.key] || [], {
        placeholder: group.isEmoji ? '🔥 ❤️' : 'база, топ',
        split: group.isEmoji ? splitEmojis : splitWords,
        limit: 50,
        onAdd: (items) => post('add', items),
        onRemove: (item) => post('remove', [item]),
      });
      editors.push([group.key, editor]);
      repCard.appendChild(editor.node);
    }
    const repResetBtn = el('button', {
      class: 'btn secondary',
      type: 'button',
      style: 'margin-top:10px',
      text: 'Сбросить триггеры к стандартным',
      onClick: async () => {
        if (!(await confirmAction('Вернуть стандартные слова и эмодзи репутации?'))) return;
        repResetBtn.disabled = true;
        try {
          const res = await send('rep-triggers', 'POST', { op: 'reset', is_emoji: false, items: [] });
          if (res.rep_triggers) s.rep_triggers = res.rep_triggers;
          for (const [key, editor] of editors) editor.render(s.rep_triggers[key] || []);
        } catch (err) {
          showToast(err?.message || SAVE_FAILED);
        } finally {
          repResetBtn.disabled = false;
        }
      },
    });
    repCard.appendChild(repResetBtn);
  }
  $content.appendChild(repCard);

  // 7. Challenges and custom word dictionaries
  const dicts = s.word_dicts || { slang: [], toxic: [] };
  const dictEditor = (category, title) => {
    const post = async (action, words) => {
      const res = await send('words-dict', 'POST', { category, action, words });
      if (res.word_dicts) Object.assign(dicts, res.word_dicts);
      return dicts[category] || [];
    };
    return chipEditor(title, dicts[category] || [], {
      placeholder: 'слово, еще слово',
      split: splitWords,
      limit: 100,
      onAdd: (words) => post('add', words),
      onRemove: (word) => post('del', [word]),
    }).node;
  };
  $content.appendChild(
    el('div', { class: 'card' }, [
      el('div', { class: 'card-title', text: '🛡 Челленджи и словари слов' }),
      toggleRow('Хардкор «Без мата»', s.nofuck_hardcore, (v) => savePatch({ nofuck_hardcore: v })),
      toggleRow('Фильтр мата в викторине', s.quiz_profanity_filter, async (v) => {
        await savePatch({ quiz_profanity_filter: v });
        state.profanityFilter = v;
      }),
      toggleRow('Табу только для админов', s.taboo_admin_only, (v) => savePatch({ taboo_admin_only: v })),
      dictEditor('slang', 'Свой сленг'),
      dictEditor('toxic', 'Свои токсичные слова'),
    ])
  );
}

function toggleRow(label, checked, onChange) {
  const input = el('input', {
    class: 'toggle-switch',
    type: 'checkbox',
    checked: Boolean(checked),
    onChange: async (e) => {
      const next = e.target.checked;
      input.disabled = true;
      haptic('impact', 'light');
      try {
        await onChange(next);
      } catch (err) {
        input.checked = !next;
        if (!err?.cancelled) showToast(err?.message || 'Не удалось сохранить.');
      } finally {
        input.disabled = false;
      }
    },
  });
  return el('label', { class: 'toggle-row' }, [el('span', { text: label }), input]);
}

function emptyBox(text) {
  return el('div', { class: 'empty-box' }, [
    el('img', { src: '/assets/empty-state.webp', alt: '' }),
    el('div', { class: 'muted', text }),
  ]);
}

document.querySelectorAll('.nav-btn').forEach((btn) => {
  btn.addEventListener('click', () => {
    if (btn.dataset.tab === state.activeTab) return;
    haptic('impact', 'light');
    state.activeTab = btn.dataset.tab;
    syncTabs();
    renderActiveTab();
  });
});

$btnSettings.addEventListener('click', () => {
  haptic('impact', 'light');
  state.activeTab = 'more';
  state.moreSub = state.isAdmin ? 'admin' : 'privacy';
  syncTabs();
  renderActiveTab();
});

const $meShareDialog = document.getElementById('me-share-dialog');
const $meShareSend = document.getElementById('me-share-send');
const $meShareCancel = document.getElementById('me-share-cancel');
const $meSharePreviewStatus = document.getElementById('me-share-preview-status');
const $meSharePreviewImg = document.getElementById('me-share-preview-img');
const $meShareError = document.getElementById('me-share-error');

const ME_SHARE_IDS = [
  'me-share-chat-title',
  'me-share-messages',
  'me-share-lexicon',
  'me-share-reputation',
  'me-share-achievements',
  'me-share-top-words',
];

let sharePreviewGen = 0;
let sharePreviewTimer = null;
let sharePreviewAbort = null;
let meSharePreviewUrl = null;
let meShareSending = false;
let meShareSessionGen = 0;

function meShareChecks() {
  const get = (id) => document.getElementById(id);
  return {
    show_chat_title: get('me-share-chat-title').checked,
    show_messages: get('me-share-messages').checked,
    show_lexicon: get('me-share-lexicon').checked,
    show_reputation: get('me-share-reputation').checked,
    show_achievements: get('me-share-achievements').checked,
    show_top_words: get('me-share-top-words').checked,
  };
}

function meShareHasAnyMetric(c) {
  return c.show_messages || c.show_lexicon || c.show_reputation
    || c.show_achievements || c.show_top_words;
}

function revokeMeSharePreview() {
  if (meSharePreviewUrl) {
    URL.revokeObjectURL(meSharePreviewUrl);
    meSharePreviewUrl = null;
  }
}

function clearSharePreview() {
  if (sharePreviewTimer) {
    clearTimeout(sharePreviewTimer);
    sharePreviewTimer = null;
  }
  if (sharePreviewAbort) {
    sharePreviewAbort.abort();
    sharePreviewAbort = null;
  }
  sharePreviewGen += 1;
  revokeMeSharePreview();
  $meSharePreviewImg.src = '';
  $meSharePreviewImg.classList.add('hidden');
}

function refreshMeSharePreview(immediate = false) {
  const c = meShareChecks();
  if (!meShareHasAnyMetric(c)) {
    clearSharePreview();
    $meSharePreviewStatus.classList.add('hidden');
    $meShareError.textContent = 'Выберите хотя бы один показатель.';
    $meShareError.classList.remove('hidden');
    if (!meShareSending) $meShareSend.disabled = true;
    return;
  }
  $meShareError.classList.add('hidden');
  if (!meShareSending) $meShareSend.disabled = false;

  clearSharePreview();
  const gen = sharePreviewGen;
  $meSharePreviewStatus.classList.remove('hidden');
  $meSharePreviewStatus.textContent = 'Собираем превью...';

  const runFetch = () => {
    sharePreviewTimer = null;
    const controller = new AbortController();
    sharePreviewAbort = controller;
    const params = new URLSearchParams({
      chat_id: String(state.chatId ?? ''),
      show_chat_title: String(c.show_chat_title),
      show_messages: String(c.show_messages),
      show_lexicon: String(c.show_lexicon),
      show_reputation: String(c.show_reputation),
      show_achievements: String(c.show_achievements),
      show_top_words: String(c.show_top_words),
    });
    fetch('/api/v1/stats/me/card?' + params.toString(), {
      headers: authHeaders(),
      signal: controller.signal,
    })
      .then((r) => {
        if (!r.ok) throw new Error('preview http ' + r.status);
        return r.blob();
      })
      .then((blob) => {
        if (gen !== sharePreviewGen) return;
        sharePreviewAbort = null;
        meSharePreviewUrl = URL.createObjectURL(blob);
        $meSharePreviewImg.src = meSharePreviewUrl;
        $meSharePreviewImg.classList.remove('hidden');
        $meSharePreviewStatus.classList.add('hidden');
      })
      .catch((err) => {
        if (err && err.name === 'AbortError') return;
        if (gen !== sharePreviewGen) return;
        sharePreviewAbort = null;
        $meSharePreviewStatus.textContent = 'Превью недоступно.';
      });
  };

  if (immediate) {
    runFetch();
  } else {
    sharePreviewTimer = setTimeout(runFetch, 150);
  }
}

function openMeShareDialog(preset) {
  const hasReputation = Boolean(state.modules && state.modules.reputation);
  const hasArchive = Boolean(state.archiveTexts);
  const defaults = {
    'me-share-chat-title': false,
    'me-share-messages': true,
    'me-share-lexicon': true,
    'me-share-reputation': hasReputation,
    'me-share-achievements': true,
    'me-share-top-words': false,
  };
  if (preset === 'achievements') {
    defaults['me-share-messages'] = false;
    defaults['me-share-lexicon'] = false;
    defaults['me-share-reputation'] = false;
    defaults['me-share-top-words'] = false;
  }
  for (const id of ME_SHARE_IDS) {
    const input = document.getElementById(id);
    input.checked = defaults[id];
    input.disabled = false;
  }
  document.getElementById('me-share-reputation').disabled = !hasReputation;
  document.getElementById('me-share-top-words').disabled = !hasArchive;

  meShareSessionGen += 1;
  meShareSending = false;
  clearSharePreview();
  $meShareError.textContent = '';
  $meShareError.classList.add('hidden');

  $meShareDialog.returnValue = '';
  $meShareDialog.showModal();
  refreshMeSharePreview(true);
  haptic('impact', 'light');
  if (preset === 'achievements') {
    document.getElementById('me-share-achievements').focus();
  }
}

if ($meShareDialog) {
  $meShareCancel.addEventListener('click', () => $meShareDialog.close());

  $meShareDialog.addEventListener('close', () => {
    meShareSessionGen += 1;
    meShareSending = false;
    clearSharePreview();
    $meShareDialog.returnValue = '';
  });

  for (const id of ME_SHARE_IDS) {
    document.getElementById(id).addEventListener('change', () => refreshMeSharePreview(false));
  }

  $meShareSend.addEventListener('click', async () => {
    if (meShareSending) return;
    if (!(tg?.isVersionAtLeast?.('8.0') && typeof tg?.shareMessage === 'function')) {
      $meShareError.textContent = 'Обновите Telegram, чтобы отправить карточку в чат.';
      $meShareError.classList.remove('hidden');
      return;
    }
    const c = meShareChecks();
    if (!meShareHasAnyMetric(c)) return;
    const mySession = meShareSessionGen;
    meShareSending = true;
    $meShareSend.disabled = true;
    $meShareError.classList.add('hidden');
    try {
      const res = await apiJson('/api/v1/stats/me/share', {
        method: 'POST',
        body: {
          chat_id: state.chatId,
          show_chat_title: c.show_chat_title,
          show_messages: c.show_messages,
          show_lexicon: c.show_lexicon,
          show_reputation: c.show_reputation,
          show_achievements: c.show_achievements,
          show_top_words: c.show_top_words,
        },
      });
      if (mySession !== meShareSessionGen || !$meShareDialog.open) return;
      tg.shareMessage(res.prepared_message_id, (sent) => {
        if (sent) showToast('Карточка отправлена.');
      });
      $meShareDialog.close();
    } catch (err) {
      if (mySession !== meShareSessionGen || !$meShareDialog.open) return;
      $meShareError.textContent = err?.message || 'Не удалось подготовить карточку.';
      $meShareError.classList.remove('hidden');
    } finally {
      meShareSending = false;
      $meShareSend.disabled = !meShareHasAnyMetric(meShareChecks());
    }
  });
}

if (typeof HTMLDialogElement !== 'undefined' && !('closedBy' in HTMLDialogElement.prototype)) {
  const outside = (e, dialog) => {
    const r = dialog.getBoundingClientRect();
    return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
  };
  for (const dialog of document.querySelectorAll('dialog[closedby="any"]')) {
    let pressedOutside = false;
    dialog.addEventListener('pointerdown', (e) => { pressedOutside = outside(e, dialog); });
    dialog.addEventListener('click', (e) => {
      if (pressedOutside && e.target === dialog && outside(e, dialog) && dialog.open) {
        pressedOutside = false;
        dialog.close();
      }
    });
  }
}

bootstrap();
