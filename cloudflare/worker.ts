import { Container } from "@cloudflare/containers";
import { env } from "cloudflare:workers";

export interface Env {
  AFRAMP_CONTAINER: DurableObjectNamespace<AframpContainer>;
  DATABASE_URL: string;
  JWT_SECRET: string;
  WEBHOOK_SECRET: string;
  WALLET_ENCRYPTION_KEY: string;
  STELLAR_SYSTEM_WALLET_ADDRESS: string;
  PAYSTACK_SECRET_KEY: string;
  APP_BIND_ADDR: string;
  STELLAR_HORIZON_URL: string;
  STELLAR_POLL_INTERVAL_SECS: string;
  CORS_ALLOWED_ORIGINS: string;
  COOKIE_SECURE: string;
  COOKIE_SAME_SITE: string;
  /** Secret required from callers before a request reaches the container. */
  AFRAMP_EDGE_SECRET: string;
}

// One named instance prevents duplicate Stellar polling and is sufficient for
// this stateful API. Scale only after moving polling to a singleton job.
export class AframpContainer extends Container {
  defaultPort = 3000;
  sleepAfter = "10m";

  envVars = {
    DATABASE_URL: env.DATABASE_URL,
    JWT_SECRET: env.JWT_SECRET,
    WEBHOOK_SECRET: env.WEBHOOK_SECRET,
    WALLET_ENCRYPTION_KEY: env.WALLET_ENCRYPTION_KEY,
    STELLAR_SYSTEM_WALLET_ADDRESS: env.STELLAR_SYSTEM_WALLET_ADDRESS,
    PAYSTACK_SECRET_KEY: env.PAYSTACK_SECRET_KEY,
    APP_BIND_ADDR: env.APP_BIND_ADDR,
    STELLAR_HORIZON_URL: env.STELLAR_HORIZON_URL,
    STELLAR_POLL_INTERVAL_SECS: env.STELLAR_POLL_INTERVAL_SECS,
    CORS_ALLOWED_ORIGINS: env.CORS_ALLOWED_ORIGINS,
    COOKIE_SECURE: env.COOKIE_SECURE,
    COOKIE_SAME_SITE: env.COOKIE_SAME_SITE,
  };
}

function primaryContainer(env: Env) {
  return env.AFRAMP_CONTAINER.getByName("primary");
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const supplied = request.headers.get("X-Aframp-Edge-Secret");
    if (!env.AFRAMP_EDGE_SECRET || supplied !== env.AFRAMP_EDGE_SECRET) {
      return new Response("Unauthorized", { status: 401 });
    }

    // Never trust a client-supplied forwarding chain. The container sees only
    // the address Cloudflare established for this request.
    const headers = new Headers(request.headers);
    headers.delete("X-Aframp-Edge-Secret");
    headers.set(
      "X-Forwarded-For",
      request.headers.get("CF-Connecting-IP") ?? "unknown",
    );
    return primaryContainer(env).fetch(new Request(request, { headers }));
  },

  // Keep the singleton alive so the backend's 60-second Stellar polling loop
  // continues even when the API has no browser traffic.
  async scheduled(_controller: ScheduledController, env: Env): Promise<void> {
    const response = await primaryContainer(env).fetch(
      new Request("http://container.internal/health"),
    );

    // Cloudflare's cron worker expects a 200 response from health check
    // targets. Surface a non-200 so the cron run is marked as failed instead
    // of silently succeeding against a broken container.
    if (response.status !== 200) {
      throw new Error(
        `Health check failed with status ${response.status}`,
      );
    }
  },
} satisfies ExportedHandler<Env>;
