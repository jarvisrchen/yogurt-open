import { QueryClient } from "@tanstack/react-query";

// retry: 1 covers the cold-start race between the Vite dev server and axum.
// Mutations never retry so a POST/PATCH cannot double-apply.
// The server is on this Mac, so a network that is down pauses nothing.
export const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      networkMode: "always",
      // Off by default with "always", but a Cloud status that failed offline should come back.
      refetchOnReconnect: true,
      staleTime: 30_000,
      refetchOnWindowFocus: false,
      retry: 1,
    },
    mutations: { retry: 0, networkMode: "always" },
  },
});
