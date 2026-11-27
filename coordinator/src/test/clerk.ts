/**
 * A stand-in for the parts of Clerk's Backend API the Coordinator calls: API keys, which it
 * makes, verifies and revokes Agents' keys through (ADR-0018), and users, Organizations and
 * their memberships, which say who is a Member of each shared Workspace (ADR-0016). It
 * answers in Clerk's shapes, so the Coordinator's real `@clerk/backend` client talks to it.
 *
 * Organization invitations (ADR-0022) are kept as Clerk keeps them: a user sees the pending
 * ones sent to their verified email addresses. Each has a `url`, the link Clerk's email
 * carries. A request to it with {@link ACCEPTING_USER} as a header is that user opening the
 * link and accepting in Clerk's hosted pages.
 *
 * A user the fake hasn't heard of exists, belongs to no Organization and may create them, so
 * tests that never think about Organizations need set nothing up.
 */

/** One API key, as the fake keeps it. */
export type FakeKey = {
  id: string;
  secret: string;
  name: string;
  subject: string;
  claims: Record<string, unknown> | null;
  createdBy: string | null;
  revoked: boolean;
};

/** One Organization member's role. Clerk's two default roles. */
export type FakeRole = "org:admin" | "org:member";

/** One Organization, as the fake keeps it. */
export type FakeOrganization = {
  id: string;
  name: string;
  createdBy: string | null;
  /** Its members' roles, by Clerk user ID. */
  members: Map<string, FakeRole>;
};

/** One Organization invitation, as the fake keeps it. */
export type FakeInvitation = {
  id: string;
  organizationId: string;
  email: string;
  status: "pending" | "accepted" | "revoked";
  privateMetadata: Record<string, unknown>;
  createdAt: number;
};

/** One user, as the fake keeps it. */
export type FakeUser = {
  id: string;
  email: string;
  /** Whether Clerk verified `email`. Restricted sign-up verifies it at sign-up. */
  emailVerified: boolean;
  firstName: string | null;
  lastName: string | null;
  /** Whether the user may create Organizations: Clerk's "Allow user-created organizations". */
  createOrganizationEnabled: boolean;
};

/** Where the fake's invitation links point. */
const ACCEPT = "https://accounts.clerk.test/accept-invitation";

/** The header naming who opens an invitation link, as their Clerk session would. */
export const ACCEPTING_USER = "x-fake-clerk-user";

/** Clerk serves API keys without the API version in the path. */
const API_KEYS = "https://api.clerk.com/api_keys";
/** Clerk serves users and Organizations under its API version. */
const USERS = "https://api.clerk.com/v1/users";
const ORGANIZATIONS = "https://api.clerk.com/v1/organizations";

export class FakeClerk {
  readonly keys: FakeKey[] = [];
  readonly organizations: FakeOrganization[] = [];
  readonly users = new Map<string, FakeUser>();
  readonly invitations: FakeInvitation[] = [];
  /** How many times the Coordinator asked to verify a key. */
  verifications = 0;
  /** How many times the Coordinator asked for a user's Organization memberships. */
  membershipLookups = 0;
  /** When set, every call fails with this HTTP status. */
  failWith: number | null = null;

  /** Forgets every key, Organization, user and count, and stops failing. */
  reset(): void {
    this.keys.length = 0;
    this.organizations.length = 0;
    this.users.clear();
    this.invitations.length = 0;
    this.verifications = 0;
    this.membershipLookups = 0;
    this.failWith = null;
  }

  /**
   * Makes a key outside the Coordinator, as a user can through Clerk's Frontend API, and
   * returns its secret.
   */
  userMadeKey(subject: string, claims: Record<string, unknown> | null = null): string {
    return this.#add({ name: "my own key", subject, claims, createdBy: subject }).secret;
  }

  /** Signs `id` up with `email`, as Clerk would at their first sign-in. */
  addUser(
    id: string,
    email: string,
    options: {
      createOrganizationEnabled?: boolean;
      emailVerified?: boolean;
      firstName?: string;
      lastName?: string;
    } = {},
  ): void {
    this.users.set(id, {
      id,
      email,
      emailVerified: options.emailVerified ?? true,
      firstName: options.firstName ?? null,
      lastName: options.lastName ?? null,
      createOrganizationEnabled: options.createOrganizationEnabled ?? true,
    });
  }

  /**
   * Makes an Organization outside the Coordinator, as Clerk's dashboard can, with `admins`
   * and `members`, and returns it.
   */
  addOrganization(
    name: string,
    roles: { admins?: string[]; members?: string[] } = {},
  ): FakeOrganization {
    const organization = this.#organization(name, null);
    for (const id of roles.admins ?? []) {
      organization.members.set(id, "org:admin");
    }
    for (const id of roles.members ?? []) {
      organization.members.set(id, "org:member");
    }
    return organization;
  }

  /**
   * Invites `email` to the Organization `organizationId` outside the Coordinator, as Clerk's
   * dashboard can, with none of the Coordinator's metadata.
   */
  invite(organizationId: string, email: string): FakeInvitation {
    return this.#invite(organizationId, email, {});
  }

  /** The invitations to `organizationId` with `status`. */
  invitationsTo(organizationId: string, status: FakeInvitation["status"] = "pending") {
    return this.invitations.filter(
      (i) => i.organizationId === organizationId && i.status === status,
    );
  }

  /** Takes `userId` out of the Organization `organizationId`, as Clerk's dashboard can. */
  removeMember(organizationId: string, userId: string): void {
    this.organizations.find((o) => o.id === organizationId)?.members.delete(userId);
  }

  /** Wraps a `fetch` so that the Clerk endpoints the Coordinator calls answer from this fake. */
  wrap(next: typeof fetch): typeof fetch {
    return async (input, init) => {
      const request = new Request(input, init);
      const url = new URL(request.url);
      const base = `${url.origin}${url.pathname}`;
      if (base === ACCEPT) {
        return this.#acceptLink(request, url);
      }
      if ([API_KEYS, USERS, ORGANIZATIONS].some((b) => base === b || base.startsWith(`${b}/`))) {
        if (this.failWith !== null) {
          return clerkError(this.failWith, "unexpected_error", "Clerk is failing on purpose");
        }
        return this.#answer(request, url, base);
      }
      return next(request);
    };
  }

  /**
   * Accepts the invitation the link names, for the user the request names, as Clerk's hosted
   * pages do once they sign in: only a pending one to their verified email address.
   */
  #acceptLink(request: Request, url: URL): Response {
    const userId = request.headers.get(ACCEPTING_USER);
    const invitation = this.invitations.find((i) => i.id === url.searchParams.get("ticket"));
    const user = userId === null ? undefined : this.users.get(userId);
    const organization = this.organizations.find((o) => o.id === invitation?.organizationId);
    if (
      invitation === undefined ||
      invitation.status !== "pending" ||
      user === undefined ||
      !user.emailVerified ||
      user.email.toLowerCase() !== invitation.email ||
      organization === undefined
    ) {
      return clerkError(400, "invitation_not_valid", "this invitation can't be accepted");
    }
    invitation.status = "accepted";
    organization.members.set(user.id, "org:member");
    return new Response("joined", { status: 200 });
  }

  async #answer(request: Request, url: URL, base: string): Promise<Response> {
    const body = (await request.json().catch(() => ({}))) as Record<string, unknown>;
    if (base === API_KEYS || base.startsWith(`${API_KEYS}/`)) {
      return this.#apiKeys(request.method, base.slice(API_KEYS.length), body);
    }
    if (base === USERS || base.startsWith(`${USERS}/`)) {
      return this.#users(request.method, base.slice(USERS.length), url.searchParams);
    }
    return this.#organizations(request.method, base.slice(ORGANIZATIONS.length), body);
  }

  #apiKeys(method: string, path: string, body: Record<string, unknown>): Response {
    if (method === "POST" && path === "") {
      const key = this.#add({
        name: String(body.name),
        subject: String(body.subject),
        claims: (body.claims as Record<string, unknown> | null) ?? null,
        createdBy: (body.created_by as string | null) ?? null,
      });
      return json(200, apiKeyJson(key, true));
    }
    if (method === "POST" && path === "/verify") {
      this.verifications += 1;
      const key = this.keys.find((k) => k.secret === body.secret);
      if (key === undefined || key.revoked) {
        return clerkError(404, "api_key_not_found", "the API key is not valid");
      }
      return json(200, apiKeyJson(key, false));
    }
    const revoke = /^\/([^/]+)\/revoke$/.exec(path);
    if (method === "POST" && revoke !== null) {
      const key = this.keys.find((k) => k.id === revoke[1]);
      if (key === undefined) {
        return clerkError(404, "resource_not_found", "no such API key");
      }
      key.revoked = true;
      return json(200, apiKeyJson(key, false));
    }
    return notInFake(method, `/api_keys${path}`);
  }

  #users(method: string, path: string, query: URLSearchParams): Response {
    if (method !== "GET") {
      return notInFake(method, `/v1/users${path}`);
    }
    const emails = query.getAll("email_address");
    const matching = () =>
      emails.length === 0
        ? [...this.users.values()]
        : [...this.users.values()].filter((u) => emails.includes(u.email));
    if (path === "") {
      return json(200, matching().map(userJson));
    }
    if (path === "/count") {
      return json(200, { object: "total_count", total_count: matching().length });
    }
    const invitations = /^\/([^/]+)\/organization_invitations$/.exec(path);
    if (invitations?.[1] !== undefined) {
      const user = this.#user(invitations[1]);
      const status = query.get("status");
      const data = this.invitations
        .filter((i) => user.emailVerified && i.email === user.email.toLowerCase())
        .filter((i) => status === null || i.status === status)
        .toSorted((a, b) => b.createdAt - a.createdAt)
        .map((i) => this.#invitationJson(i));
      return json(200, { data, total_count: data.length });
    }
    const memberships = /^\/([^/]+)\/organization_memberships$/.exec(path);
    if (memberships?.[1] !== undefined) {
      this.membershipLookups += 1;
      const userId = memberships[1];
      const data = this.organizations.flatMap((organization) => {
        const role = organization.members.get(userId);
        return role === undefined ? [] : [membershipJson(organization, userId, role)];
      });
      return json(200, { data, total_count: data.length });
    }
    const one = /^\/([^/]+)$/.exec(path);
    if (one?.[1] !== undefined) {
      return json(200, userJson(this.#user(one[1])));
    }
    return notInFake(method, `/v1/users${path}`);
  }

  #organizations(method: string, path: string, body: Record<string, unknown>): Response {
    if (method === "POST" && path === "") {
      const createdBy = typeof body.created_by === "string" ? body.created_by : null;
      const organization = this.#organization(String(body.name), createdBy);
      if (createdBy !== null) {
        // Clerk makes the creator the Organization's first Admin.
        organization.members.set(createdBy, "org:admin");
      }
      return json(200, organizationJson(organization));
    }
    const invited = /^\/([^/]+)\/invitations$/.exec(path);
    if (method === "POST" && invited?.[1] !== undefined) {
      const organization = this.organizations.find((o) => o.id === invited[1]);
      if (organization === undefined) {
        return clerkError(404, "resource_not_found", "no such Organization");
      }
      const email = String(body.email_address).toLowerCase();
      const member = [...organization.members.keys()].some(
        (id) => this.#user(id).email.toLowerCase() === email,
      );
      if (member) {
        return clerkError(
          400,
          "already_a_member_in_organization",
          "the user is already a member of the Organization",
        );
      }
      if (this.invitationsTo(organization.id).some((i) => i.email === email)) {
        return clerkError(422, "duplicate_record", "there is a pending invitation already");
      }
      const metadata = (body.private_metadata as Record<string, unknown> | undefined) ?? {};
      return json(200, this.#invitationJson(this.#invite(organization.id, email, metadata)));
    }
    const revoked = /^\/([^/]+)\/invitations\/([^/]+)\/revoke$/.exec(path);
    if (method === "POST" && revoked !== null) {
      const invitation = this.invitations.find(
        (i) => i.organizationId === revoked[1] && i.id === revoked[2],
      );
      if (invitation === undefined) {
        return clerkError(404, "resource_not_found", "no such invitation");
      }
      if (invitation.status !== "pending") {
        return clerkError(400, "organization_invitation_not_pending", "it isn't pending");
      }
      invitation.status = "revoked";
      return json(200, this.#invitationJson(invitation));
    }
    const memberships = /^\/([^/]+)\/memberships$/.exec(path);
    if (method === "POST" && memberships !== null) {
      const organization = this.organizations.find((o) => o.id === memberships[1]);
      if (organization === undefined) {
        return clerkError(404, "resource_not_found", "no such Organization");
      }
      const userId = String(body.user_id);
      if (organization.members.has(userId)) {
        return clerkError(
          422,
          "already_a_member_in_organization",
          "the user is already a member of the Organization",
        );
      }
      const role = body.role === "org:admin" ? "org:admin" : "org:member";
      organization.members.set(userId, role);
      return json(200, membershipJson(organization, userId, role));
    }
    return notInFake(method, `/v1/organizations${path}`);
  }

  /** The user `id`, made up with the defaults if the fake hasn't heard of them. */
  #user(id: string): FakeUser {
    const known = this.users.get(id);
    if (known !== undefined) {
      return known;
    }
    const user: FakeUser = {
      id,
      email: `${id}@example.test`,
      emailVerified: true,
      firstName: null,
      lastName: null,
      createOrganizationEnabled: true,
    };
    this.users.set(id, user);
    return user;
  }

  #organization(name: string, createdBy: string | null): FakeOrganization {
    const organization = {
      id: `org_fake${this.organizations.length + 1}${crypto.randomUUID().replaceAll("-", "")}`,
      name,
      createdBy,
      members: new Map<string, FakeRole>(),
    };
    this.organizations.push(organization);
    return organization;
  }

  #invite(
    organizationId: string,
    email: string,
    privateMetadata: Record<string, unknown>,
  ): FakeInvitation {
    const invitation: FakeInvitation = {
      id: `orginv_${this.invitations.length + 1}`,
      organizationId,
      email: email.toLowerCase(),
      status: "pending",
      privateMetadata,
      // Strictly increasing, so the newest is always last.
      createdAt: Date.now() + this.invitations.length,
    };
    this.invitations.push(invitation);
    return invitation;
  }

  #invitationJson(invitation: FakeInvitation): Record<string, unknown> {
    const organization = this.organizations.find((o) => o.id === invitation.organizationId);
    return {
      object: "organization_invitation",
      id: invitation.id,
      email_address: invitation.email,
      role: "org:member",
      role_name: "Member",
      organization_id: invitation.organizationId,
      status: invitation.status,
      public_metadata: {},
      private_metadata: invitation.privateMetadata,
      url: `${ACCEPT}?ticket=${invitation.id}`,
      public_organization_data:
        organization === undefined
          ? null
          : {
              id: organization.id,
              name: organization.name,
              slug: organization.id,
              image_url: "",
              has_image: false,
            },
      created_at: invitation.createdAt,
      updated_at: invitation.createdAt,
      expires_at: invitation.createdAt + 30 * 24 * 60 * 60 * 1000,
    };
  }

  #add(fields: Omit<FakeKey, "id" | "secret" | "revoked">): FakeKey {
    const n = this.keys.length + 1;
    const key = {
      ...fields,
      id: `ak_id_${n}_${crypto.randomUUID()}`,
      secret: `ak_secret_${n}_${crypto.randomUUID()}`,
      revoked: false,
    };
    this.keys.push(key);
    return key;
  }
}

function apiKeyJson(key: FakeKey, withSecret: boolean): Record<string, unknown> {
  const now = Date.now();
  return {
    object: "api_key",
    id: key.id,
    type: "api_key",
    name: key.name,
    subject: key.subject,
    scopes: [],
    claims: key.claims,
    revoked: key.revoked,
    revocation_reason: null,
    expired: false,
    expiration: null,
    created_by: key.createdBy,
    description: null,
    last_used_at: null,
    created_at: now,
    updated_at: now,
    ...(withSecret ? { secret: key.secret } : {}),
  };
}

function userJson(user: FakeUser): Record<string, unknown> {
  const emailId = `idn_${user.id}`;
  return {
    object: "user",
    id: user.id,
    primary_email_address_id: emailId,
    first_name: user.firstName,
    last_name: user.lastName,
    email_addresses: [
      {
        object: "email_address",
        id: emailId,
        email_address: user.email,
        verification: {
          status: user.emailVerified ? "verified" : "unverified",
          strategy: "email_code",
          attempts: null,
          expire_at: null,
        },
        linked_to: [],
      },
    ],
    phone_numbers: [],
    web3_wallets: [],
    external_accounts: [],
    enterprise_accounts: [],
    public_metadata: {},
    private_metadata: {},
    unsafe_metadata: {},
    create_organization_enabled: user.createOrganizationEnabled,
    created_at: 0,
    updated_at: 0,
  };
}

function organizationJson(organization: FakeOrganization): Record<string, unknown> {
  return {
    object: "organization",
    id: organization.id,
    name: organization.name,
    slug: organization.id,
    image_url: "",
    has_image: false,
    members_count: organization.members.size,
    max_allowed_memberships: 20,
    admin_delete_enabled: true,
    public_metadata: {},
    private_metadata: {},
    created_by: organization.createdBy,
    created_at: 0,
    updated_at: 0,
  };
}

function membershipJson(
  organization: FakeOrganization,
  userId: string,
  role: FakeRole,
): Record<string, unknown> {
  return {
    object: "organization_membership",
    id: `orgmem_${organization.id}_${userId}`,
    role,
    permissions: [],
    public_metadata: {},
    private_metadata: {},
    created_at: 0,
    updated_at: 0,
    organization: organizationJson(organization),
    public_user_data: {
      identifier: userId,
      first_name: null,
      last_name: null,
      image_url: "",
      has_image: false,
      user_id: userId,
    },
  };
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function clerkError(status: number, code: string, message: string): Response {
  return json(status, { errors: [{ code, message, long_message: message }] });
}

function notInFake(method: string, path: string): Response {
  return clerkError(404, "resource_not_found", `the fake has no ${method} ${path}`);
}
