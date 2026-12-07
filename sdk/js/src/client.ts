import type { EventEnvelope, ProfileView } from "./types.js";

export interface PyCustomerHubClientOptions {
  baseUrl: string;
  /**
   * Admin API key. Every non-`/v1/*` route requires
   * `Authorization: Bearer <key>` (see `PYCUSTOMERHUB_API_KEY(S)`).
   */
  apiKey?: string;
  /** Injected transport for tests or non-global fetch runtimes. */
  fetch?: typeof fetch;
}

export class ApiError extends Error {
  constructor(
    public readonly status: number,
    message: string,
  ) {
    super(message);
    this.name = "ApiError";
  }
}

export class PyCustomerHubClient {
  private readonly baseUrl: string;
  private readonly apiKey: string | undefined;
  private readonly fetchImpl: typeof fetch;

  constructor(options: PyCustomerHubClientOptions) {
    this.baseUrl = options.baseUrl.replace(/\/$/, "");
    this.apiKey = options.apiKey;
    this.fetchImpl = options.fetch ?? fetch;
  }

  private headers(extra: Record<string, string> = {}): Record<string, string> {
    return this.apiKey ? { ...extra, authorization: `Bearer ${this.apiKey}` } : extra;
  }

  async sendEvent(envelope: EventEnvelope): Promise<{ event_id: string }> {
    const res = await this.fetchImpl(`${this.baseUrl}/events`, {
      method: "POST",
      headers: this.headers({ "content-type": "application/json" }),
      body: JSON.stringify(envelope),
    });
    if (!res.ok) {
      throw new ApiError(res.status, `POST /events failed: ${await res.text()}`);
    }
    return (await res.json()) as { event_id: string };
  }

  async getProfile(profileId: string): Promise<ProfileView | null> {
    const res = await this.fetchImpl(`${this.baseUrl}/profiles/${profileId}`, {
      headers: this.headers(),
    });
    if (res.status === 404) return null;
    if (!res.ok) {
      throw new ApiError(res.status, `GET /profiles/${profileId} failed: ${await res.text()}`);
    }
    return (await res.json()) as ProfileView;
  }

  async findProfileByIdentity(
    tenantId: string,
    namespace: string,
    value: string,
  ): Promise<ProfileView | null> {
    const params = new URLSearchParams({ tenant_id: tenantId, namespace, value });
    const res = await this.fetchImpl(`${this.baseUrl}/profiles/by-identity?${params}`, {
      headers: this.headers(),
    });
    if (res.status === 404) return null;
    if (!res.ok) {
      throw new ApiError(res.status, `GET /profiles/by-identity failed: ${await res.text()}`);
    }
    return (await res.json()) as ProfileView;
  }
}

export type {
  ActivationSummary,
  AttributeOp,
  AudienceDefinition,
  AudienceStatus,
  BlockedProfile,
  Channel,
  Condition,
  ConsentEvent,
  ConsentState,
  ConsentView,
  ContactPolicy,
  DeadLetterEventView,
  Destination,
  Effect,
  EventDetail,
  EventEnvelope,
  EventSource,
  EventSummary,
  FieldDef,
  FieldProvenance,
  FieldType,
  IdentityAuditEntry,
  IdentityAuditKind,
  IdentityNode,
  IdentityRef,
  IdentityView,
  JourneyDefinition,
  JourneyRun,
  JourneyRunEvent,
  JourneyStatus,
  Membership,
  MembershipKind,
  MergeSuggestion,
  MessageTemplate,
  MixinDef,
  MixinStatus,
  Node,
  NodeKind,
  Policy,
  PolicySimulateResponse,
  ProfileView,
  Reason,
  RenderedTemplate,
  RunEventKind,
  RunStatus,
  SchemaDefinition,
  SchemaRef,
  SchemaStatus,
  SplitBranch,
  Trigger,
} from "./types.js";
