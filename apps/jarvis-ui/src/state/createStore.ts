import { useSyncExternalStore } from "react";

export type StateUpdater<T> = Partial<T> | ((prev: T) => T);

export interface Store<T> {
  getState: () => T;
  setState: (updater: StateUpdater<T>) => void;
  subscribe: (listener: () => void) => () => void;
}

export function createStore<T extends object>(initialState: T): Store<T> {
  let state = initialState;
  const listeners = new Set<() => void>();

  const getState = () => state;

  const setState = (updater: StateUpdater<T>) => {
    const next =
      typeof updater === "function"
        ? (updater as (prev: T) => T)(state)
        : { ...state, ...updater };
    if (Object.is(next, state)) return;
    state = next;
    for (const listener of listeners) {
      listener();
    }
  };

  const subscribe = (listener: () => void) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  };

  return { getState, setState, subscribe };
}

export function useStore<T extends object, S = T>(
  store: Store<T>,
  selector: (state: T) => S = (s) => s as unknown as S
): S {
  return useSyncExternalStore(
    store.subscribe,
    () => selector(store.getState()),
    () => selector(store.getState())
  );
}
