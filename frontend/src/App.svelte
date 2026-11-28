<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type Channel, type Member, type Profile, type Word, type WordInput } from './api';

  type Tab = 'home' | 'add' | 'dictionary';
  const tabs = [
    { id: 'home', icon: '⌂', label: 'Сегодня' },
    { id: 'add', icon: '＋', label: 'Добавить' },
    { id: 'dictionary', icon: '文', label: 'Слова' },
  ] as const;

  let profile = $state<Profile>();
  let tab = $state<Tab>('home');
  let members = $state<Member[]>([]);
  let channels = $state<Channel[]>([]);
  let review = $state<Word[]>([]);
  let words = $state<Word[]>([]);
  let dictionaryId = $state<number>();
  let channelDictionaryId = $state<number>();
  let dictionaryName = $state('');
  let inviteInput = $state('');
  let inviteCode = $state('');
  let channelInput = $state('');
  let word = $state<WordInput>({ hanzi: '', pinyin: '', translation: '' });
  let status = $state('');
  let booting = $state(true);
  let busy = $state(false);
  let showSettings = $state(false);
  let timer: ReturnType<typeof setTimeout>;

  const owner = $derived(profile?.dictionaries.some(d => d.id === profile?.dictionary_id && d.role === 'owner'));
  const owned = $derived(profile?.dictionaries.filter(d => d.role === 'owner') ?? []);
  const name = $derived(profile?.user.first_name || 'друг');
  const firstName = $derived(name.split(' ')[0]);

  onMount(() => {
    const telegram = (window as Window & { Telegram?: { WebApp?: { initData: string; ready(): void; expand(): void } } }).Telegram?.WebApp;
    telegram?.ready();
    telegram?.expand();
    async function boot() {
      try {
        if (telegram?.initData) await api('/auth', { initData: telegram.initData });
        await refresh();
      } catch { notify('Открой приложение из Telegram'); }
      finally { booting = false; }
    }
    void boot();
    return () => clearTimeout(timer);
  });

  function notify(message: string) {
    clearTimeout(timer); status = message;
    timer = setTimeout(() => { status = ''; }, 2400);
  }

  async function run(action: () => Promise<void>) {
    if (busy) return;
    busy = true;
    try { await action(); }
    catch (error) { notify(error instanceof Error ? error.message : 'Ошибка'); }
    finally { busy = false; }
  }

  async function loadMembers(id: number) { members = (await api<{ members: Member[] }>(`/dictionaries/${id}/members`)).members; }
  async function loadChannels() { channels = (await api<{ channels: Channel[] }>('/channels')).channels; }
  async function loadReview() { review = (await api<{ words: Word[] }>('/review')).words; }
  async function loadWords() { words = (await api<{ words: Word[] }>('/words')).words; }

  async function refresh() {
    const next = await api<Profile>('/me');
    if (profile?.dictionary_id !== next.dictionary_id) { inviteCode = ''; members = []; review = []; words = []; }
    profile = next; dictionaryId = next.dictionary_id;
    if (!next.dictionaries.some(d => d.id === channelDictionaryId && d.role === 'owner')) channelDictionaryId = next.dictionaries.find(d => d.role === 'owner')?.id;
    await Promise.all([loadMembers(next.dictionary_id), loadChannels(), loadReview(), ...(tab === 'dictionary' ? [loadWords()] : [])]);
  }

  async function selectDictionary(id: number) { await api('/dictionaries/select', { dictionary_id: id }); await refresh(); }
  function changeDictionary(event: Event) {
    const id = Number((event.currentTarget as HTMLSelectElement).value);
    void run(async () => { if (Number.isSafeInteger(id) && id > 0) await selectDictionary(id); notify('Словарь выбран'); });
  }
  function createDictionary() { void run(async () => { const value = dictionaryName.trim(); if (!value) return notify('Введите название'); const data = await api<{ dictionary_id: number }>('/dictionaries', { name: value }); dictionaryName = ''; await selectDictionary(data.dictionary_id); notify('Словарь создан'); }); }
  function redeemInvite() { void run(async () => { const code = inviteInput.trim(); if (!code) return notify('Введите код'); const data = await api<{ dictionary_id: number }>('/dictionaries/redeem', { code }); inviteInput = ''; await selectDictionary(data.dictionary_id); notify('Вы вступили в словарь'); }); }
  function createInvite(id: number) { void run(async () => { const data = await api<{ code: string }>('/dictionaries/invite', { dictionary_id: id }); inviteCode = data.code; }); }
  function removeMember(dictionary_id: number, telegram_id: number) { void run(async () => { await api('/dictionaries/members', { dictionary_id, telegram_id }, 'DELETE'); await loadMembers(dictionary_id); notify('Участник удалён'); }); }
  function linkChannel() { void run(async () => { const channel_id = Number(channelInput); if (!channelInput.trim() || !Number.isSafeInteger(channel_id) || channelDictionaryId === undefined) return notify('Укажите ID канала и выберите словарь'); await api('/channels/link', { channel_id, dictionary_id: channelDictionaryId }); channelInput = ''; await loadChannels(); notify('Канал подключён'); }); }
  function unlinkChannel({ channel_id, dictionary_id }: Channel) { void run(async () => { await api('/channels/unlink', { channel_id, dictionary_id }); await loadChannels(); notify('Канал отключён'); }); }
  function addWord(event: SubmitEvent) { event.preventDefault(); void run(async () => { const { created } = await api<{ created: boolean }>('/words', word); word = { hanzi: '', pinyin: '', translation: '' }; tab = 'home'; notify(created ? 'Слово добавлено' : 'Такое слово уже есть'); await refresh(); }); }
  function showTab(next: Tab) { void run(async () => { tab = next; if (next === 'dictionary') await loadWords(); }); }
</script>

{#snippet cards(items: Word[], empty: string)}
  {#each items as item (item.id)}
    <article class="word-card">
      <div class="character" lang="zh">{item.hanzi}</div>
      <div class="word-copy"><div class="pinyin">{item.pinyin}</div><div class="translation">{item.translation}</div></div>
      <span class="word-arrow" aria-hidden="true">↗</span>
    </article>
  {:else}<div class="empty-card"><span class="empty-mark">◎</span><strong>{empty}</strong><span>Добавь слово, чтобы оно появилось здесь.</span></div>{/each}
{/snippet}

{#if profile}
  <main>
    <header class="topbar">
      <div class="brand"><span class="brand-mark">字</span><div><strong>hanzi</strong><small>китайский по чуть-чуть</small></div></div>
      <div class="user"><span>{name}</span><div class="avatar" aria-hidden="true">{(name || '中').slice(0, 1).toUpperCase()}</div></div>
    </header>

    {#if tab === 'home'}
      <section class="welcome" aria-labelledby="welcome-title">
        <div><p class="eyebrow">{new Date().toLocaleDateString('ru-RU', { weekday: 'long', day: 'numeric', month: 'long' })}</p><h1 id="welcome-title">Привет, {firstName}<span class="dot">.</span></h1><p class="subtitle">Твой следующий шаг — одно слово.</p></div>
        <div class="sun" aria-hidden="true">☼</div>
      </section>
      <section class="hero-card">
        <div class="hero-top"><span class="pill">СЕГОДНЯ</span><span class="streak">✦ 3 дня подряд</span></div>
        <div class="hero-character" lang="zh">学</div>
        <div class="hero-info"><div><h2>Учиться</h2><p>xué · запоминать новое</p></div><span class="hero-index">01 / {Math.max(review.length, 1).toString().padStart(2, '0')}</span></div>
      </section>
      <div class="metrics"><div><strong>{profile.total}</strong><span>в словаре</span></div><div><strong>{review.length}</strong><span>на повторение</span></div><div><strong>3</strong><span>дня подряд</span></div></div>
      <section class="section-block"><div class="section-heading"><div><p class="eyebrow">ФОКУС СЕГОДНЯ</p><h2>Повторить</h2></div><button class="text-button" onclick={() => run(loadReview)} disabled={busy}>Обновить <span>↻</span></button></div>{@render cards(review, 'Пока пусто')}</section>
      <button class="settings-toggle" class:open={showSettings} onclick={() => showSettings = !showSettings}><span class="settings-icon">⚙</span><span><strong>Управление</strong><small>Словари, участники и каналы</small></span><span class="chevron">⌄</span></button>
      {#if showSettings}
        <section class="settings-panel">
          <label class="field-label" for="dictionary">Активный словарь</label><select id="dictionary" class="input" aria-label="Выбранный словарь" bind:value={dictionaryId} onchange={changeDictionary} disabled={busy}>{#each profile.dictionaries as dictionary (dictionary.id)}<option value={dictionary.id}>{dictionary.name}{dictionary.role === 'owner' ? ' · владелец' : ''}</option>{/each}</select>
          <div class="settings-grid"><input class="input" aria-label="Название общего словаря" placeholder="Название общего словаря" maxlength="80" bind:value={dictionaryName}><button class="secondary-button" onclick={createDictionary} disabled={busy}>Создать</button><input class="input" aria-label="Код приглашения" placeholder="Код приглашения" bind:value={inviteInput}><button class="secondary-button" onclick={redeemInvite} disabled={busy}>Вступить</button></div>
          {#if owner}<button class="text-button" onclick={() => createInvite(profile!.dictionary_id)} disabled={busy}>Создать приглашение →</button>{/if}{#if inviteCode}<div class="invite">Код: <b>{inviteCode}</b> · действует 7 дней</div>{/if}
          {#each members as member (member.telegram_id)}<div class="member-row"><span>{member.first_name || member.username || member.telegram_id}<small>{member.role}</small></span>{#if owner && member.role === 'member'}<button class="text-button" onclick={() => removeMember(profile!.dictionary_id, member.telegram_id)} disabled={busy}>Убрать</button>{/if}</div>{/each}
          <div class="divider"></div><label class="field-label" for="channel">Telegram-канал</label><div class="settings-grid"><input id="channel" class="input" aria-label="ID канала" placeholder="ID канала · -100…" inputmode="numeric" bind:value={channelInput}><select class="input" aria-label="Словарь канала" bind:value={channelDictionaryId}>{#each owned as dictionary (dictionary.id)}<option value={dictionary.id}>{dictionary.name}</option>{/each}</select></div><button class="primary-button" onclick={linkChannel} disabled={busy || !owned.length}>Подключить канал</button>
          {#each channels as channel (channel.channel_id)}<div class="member-row"><span>{channel.title || channel.channel_id}<small>{channel.dictionary_name} · {channel.enabled ? 'подключён' : 'отключён'}</small></span>{#if channel.enabled}<button class="text-button" onclick={() => unlinkChannel(channel)} disabled={busy}>Отключить</button>{/if}</div>{:else}<p class="muted-note">Каналы не подключены.</p>{/each}
        </section>
      {/if}
    {:else if tab === 'add'}
      <section class="page-intro"><p class="eyebrow">РАСШИРЯЕМ СЛОВАРЬ</p><h1>Новое слово<span class="dot">.</span></h1><p class="subtitle">Добавь слово, которое встретилось сегодня.</p></section>
      <form class="add-form" onsubmit={addWord}><label>Иероглифы<input class="input character-input" placeholder="汉字" required maxlength="40" bind:value={word.hanzi}></label><label>Произношение<input class="input" placeholder="nǐ hǎo" required maxlength="80" bind:value={word.pinyin}></label><label>Перевод<input class="input" placeholder="привет" required maxlength="150" bind:value={word.translation}></label><button class="primary-button" disabled={busy}>Добавить в словарь <span>↗</span></button></form>
    {:else}
      <section class="page-intro compact"><p class="eyebrow">ТВОЯ КОЛЛЕКЦИЯ</p><h1>Мой словарь<span class="dot">.</span></h1><p class="subtitle">{words.length} слов, которые уже с тобой.</p></section><section class="section-block">{@render cards(words, 'Словарь пуст')}</section>
    {/if}
  </main>
{:else if booting}<div class="loading">Загрузка<span>…</span></div>{:else}<div class="loading">Открой приложение из Telegram</div>{/if}

{#if profile}<nav class="tabs" aria-label="Разделы">{#each tabs as item (item.id)}<button class="tab" class:active={tab === item.id} aria-current={tab === item.id ? 'page' : undefined} onclick={() => showTab(item.id)} disabled={busy}><i aria-hidden="true">{item.icon}</i><span>{item.label}</span></button>{/each}</nav>{/if}
{#if status}<div class="toast" role="status">{status}</div>{/if}
