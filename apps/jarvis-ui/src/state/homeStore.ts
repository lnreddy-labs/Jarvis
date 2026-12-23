import { createStore, useStore } from "./createStore";

export interface HomeState {
  todayRevision: number;
}

export const homeStore = createStore<HomeState>({
  todayRevision: 0,
});

export const homeActions = {
  bumpTodayRevision() {
    homeStore.setState((prev) => ({ ...prev, todayRevision: prev.todayRevision + 1 }));
  },
};

export function useHomeStore<S = HomeState>(selector?: (state: HomeState) => S): S {
  return useStore(homeStore, selector);
}
