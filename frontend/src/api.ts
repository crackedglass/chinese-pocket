export interface User {
  id: number;
  first_name?: string;
}

export type Role = 'owner' | 'member';

export interface Dictionary {
  id: number;
  name: string;
  kind: 'personal' | 'shared';
  role: Role;
}

export interface Profile {
  user: User;
  total: number;
  dictionary_id: number;
  dictionaries: Dictionary[];
}

export interface Member {
  telegram_id: number;
  first_name: string | null;
  username: string | null;
  role: Role;
}

export interface Channel {
  channel_id: number;
  title: string;
  dictionary_id: number;
  dictionary_name: string;
  enabled: 0 | 1;
}

export interface WordInput {
  hanzi: string;
  pinyin: string;
  translation: string;
}

export interface Word extends WordInput {
  id: number;
}

export async function api<T = unknown>(
  path: string,
  body?: object,
  method = body ? 'POST' : 'GET',
): Promise<T> {
  const response = await fetch('/api' + path, {
    method,
    credentials: 'same-origin',
    ...(body && { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }),
  });
  if (!response.ok) {
    const data = await response.json().catch(() => null);
    throw new Error(typeof data?.detail === 'string' ? data.detail : 'Ошибка запроса');
  }
  return response.json();
}
