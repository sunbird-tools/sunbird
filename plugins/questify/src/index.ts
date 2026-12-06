// Read only: this plugin sends nothing to Discord. It watches the quest list the app already
// fetches, tells you about new and finished quests, lists them on request, and can drop the
// ones you ignore, or all of them, from what the app is given.

const QUESTS_PATH = "/quests/@me";

/** The reward types in Discord's quest config, by their `type` number. */
const REWARDS = {
  1: "Reward code",
  2: "In-game item",
  3: "Collectible",
  4: "Orbs",
  5: "Nitro",
} as const;

const settings = phoenix.settings.define({
  notifyOnNewQuests: {
    type: "switch",
    title: "New quests",
    description: "Tell me when a quest I have not seen shows up",
    default: true,
  },
  notifyOnQuestComplete: {
    type: "switch",
    title: "Finished quests",
    description: "Tell me when a quest is complete and ready to claim",
    default: true,
  },
  rewardCodes: {
    type: "switch",
    title: "Notify for reward codes",
    description: "Quests that give a code to redeem",
    default: true,
  },
  inGameItems: {
    type: "switch",
    title: "Notify for in-game items",
    description: "Quests that give an item in a game",
    default: true,
  },
  collectibles: {
    type: "switch",
    title: "Notify for collectibles",
    description: "Quests that give an avatar decoration or similar",
    default: true,
  },
  orbs: {
    type: "switch",
    title: "Notify for orbs",
    description: "Quests that give orbs",
    default: true,
  },
  nitro: {
    type: "switch",
    title: "Notify for Nitro",
    description: "Quests that give time of Nitro",
    default: true,
  },
  ignoredQuestIds: {
    type: "text",
    title: "Ignored quests",
    description: "Comma separated quest IDs to leave out of the quest list. /quests ignore adds one",
    default: "",
  },
  hideClaimed: {
    type: "switch",
    title: "Hide claimed quests",
    description: "Leave quests whose reward I claimed out of the quest list",
    default: false,
  },
  hideExpired: {
    type: "switch",
    title: "Hide expired quests",
    description: "Leave quests that have ended out of the quest list",
    default: false,
  },
  removeQuests: {
    type: "switch",
    title: "Remove quests",
    description: "Give the app an empty quest list, so Phoenix shows no quests at all",
    default: false,
  },
});

interface Reward {
  type?: unknown;
  messages?: { name?: unknown };
}

interface RawQuest {
  id?: unknown;
  config?: {
    expires_at?: unknown;
    messages?: { quest_name?: unknown; game_title?: unknown };
    rewards_config?: { rewards?: unknown };
    task_config_v2?: { tasks?: unknown };
  };
  user_status?: { completed_at?: unknown; claimed_at?: unknown } | null;
}

interface QuestInfo {
  id: string;
  name: string;
  rewards: { type: number; name: string }[];
  tasks: string[];
  expiresAt: number | null;
  completed: boolean;
  claimed: boolean;
}

const text = (value: unknown): string => (typeof value === "string" ? value.trim() : "");

function describe(raw: unknown): QuestInfo | null {
  const quest = raw as RawQuest | null;
  const id = text(quest?.id);
  if (!quest || !id) return null;
  const messages = quest.config?.messages;
  const rewards = Array.isArray(quest.config?.rewards_config?.rewards)
    ? (quest.config.rewards_config.rewards as Reward[]).map((reward) => ({
        type: typeof reward?.type === "number" ? reward.type : 0,
        name: text(reward?.messages?.name),
      }))
    : [];
  const tasks = quest.config?.task_config_v2?.tasks;
  const expires = Date.parse(text(quest.config?.expires_at));
  return {
    id,
    name: text(messages?.quest_name) || text(messages?.game_title) || `Quest ${id}`,
    rewards,
    tasks: typeof tasks === "object" && tasks !== null ? Object.keys(tasks) : [],
    expiresAt: Number.isFinite(expires) ? expires : null,
    completed: Boolean(text(quest.user_status?.completed_at)),
    claimed: Boolean(text(quest.user_status?.claimed_at)),
  };
}

/** Whether the rewards of `quest` include a type the user wants to hear about. */
function wanted(quest: QuestInfo): boolean {
  const allowed: Record<number, boolean> = {
    1: settings.rewardCodes,
    2: settings.inGameItems,
    3: settings.collectibles,
    4: settings.orbs,
    5: settings.nitro,
  };
  // A quest with no readable reward is still worth knowing about.
  return quest.rewards.length === 0 || quest.rewards.some((reward) => allowed[reward.type] ?? true);
}

const rewardLabel = (quest: QuestInfo) =>
  quest.rewards
    .map((reward) => reward.name || REWARDS[reward.type as keyof typeof REWARDS] || "Reward")
    .join(", ") || "no reward listed";

const fromSettings = () =>
  settings.ignoredQuestIds
    .split(",")
    .map((id) => id.trim())
    .filter(Boolean);

// /quests ignore keeps its own list, since a plugin cannot write its settings.
const fromCommand = () => phoenix.storage.get<string[]>("ignored") ?? [];

const ignored = () => new Set([...fromSettings(), ...fromCommand()]);

/** Quest IDs this account has been told about, and the ones already reported finished. */
interface Known {
  seen: string[];
  finished: string[];
}

let me: string | null = null;
phoenix.discord
  .me()
  .then((user) => {
    me = user?.id ?? null;
  })
  .catch(() => {});

const key = () => `known:${me ?? "unknown"}`;
const load = (): Known | null => phoenix.storage.get<Known>(key()) ?? null;

function update(quests: QuestInfo[]) {
  const stored = load();
  const seen = new Set(stored?.seen ?? []);
  const finished = new Set(stored?.finished ?? []);
  const skip = ignored();
  // The first list this account sends only fills the record, so installing the plugin does not
  // announce every quest that already exists.
  if (stored) {
    for (const quest of quests) {
      if (skip.has(quest.id)) continue;
      if (!seen.has(quest.id) && settings.notifyOnNewQuests && wanted(quest) && !quest.claimed) {
        phoenix.ui.notify({
          title: "New quest",
          body: `${quest.name}: ${rewardLabel(quest)}`,
          durationMs: 8000,
        });
      }
      if (quest.completed && !quest.claimed && !finished.has(quest.id) && settings.notifyOnQuestComplete) {
        phoenix.ui.notify({
          title: "Quest complete",
          body: `${quest.name} is ready to claim: ${rewardLabel(quest)}`,
          durationMs: 8000,
        });
      }
    }
  }
  for (const quest of quests) {
    seen.add(quest.id);
    if (quest.completed) finished.add(quest.id);
  }
  phoenix.storage.set(key(), { seen: [...seen], finished: [...finished] } satisfies Known);
}

/** The quests the app is not given: ignored, claimed or expired ones, or all of them. */
function dropped(quest: QuestInfo | null, skip: Set<string>): boolean {
  if (!quest) return false;
  if (skip.has(quest.id)) return true;
  if (settings.hideClaimed && quest.claimed) return true;
  return settings.hideExpired && quest.expiresAt !== null && quest.expiresAt < Date.now();
}

let latest: QuestInfo[] = [];

phoenix.discord.onResponse({ method: "GET", pathPrefix: QUESTS_PATH }, (res) => {
  // `/quests/@me/claimed` and the like are other lists.
  if (res.path.split("?")[0] !== QUESTS_PATH || res.status < 200 || res.status >= 300) return;
  const body = res.json<unknown>() as { quests?: unknown } | null;
  if (typeof body !== "object" || body === null || !Array.isArray(body.quests)) return;

  const infos = body.quests.map(describe);
  latest = infos.filter((quest): quest is QuestInfo => quest !== null);
  update(latest);

  if (settings.removeQuests) return { body: { ...body, quests: [] } };
  const skip = ignored();
  const kept = body.quests.filter((_, index) => !dropped(infos[index], skip));
  if (kept.length !== body.quests.length) return { body: { ...body, quests: kept } };
});

const day = (at: number) => new Date(at).toISOString().slice(0, 10);

function status(quest: QuestInfo): string {
  if (quest.claimed) return "claimed";
  if (quest.completed) return "ready to claim";
  if (quest.expiresAt !== null && quest.expiresAt < Date.now()) return "expired";
  return "open";
}

/** Discord cuts messages at 2000 characters, so a long list goes out in parts. */
const PART = 1800;
/** Without `all`, the list stops here. */
const SHOWN = 12;

function line(quest: QuestInfo, skip: Set<string>): string {
  const parts = [
    quest.name,
    rewardLabel(quest),
    quest.tasks.join(", ").toLowerCase().replaceAll("_", " "),
    status(quest),
    quest.expiresAt === null ? "" : `until ${day(quest.expiresAt)}`,
    skip.has(quest.id) ? "ignored" : "",
    quest.id,
  ];
  return `• ${parts.filter(Boolean).join(" · ")}`;
}

/** The quests as messages: the open ones, soonest to end first, unless `all`. */
function list(all: boolean): string[] {
  if (latest.length === 0) return ["No quests yet. Open the quests page once so the app fetches them."];
  const skip = ignored();
  const wanted = all ? latest : latest.filter((quest) => !quest.claimed && status(quest) !== "expired");
  const sorted = [...wanted].sort((a, b) => (a.expiresAt ?? Infinity) - (b.expiresAt ?? Infinity));
  const shown = all ? sorted : sorted.slice(0, SHOWN);
  const lines = shown.map((quest) => line(quest, skip));
  if (!all && sorted.length > shown.length) {
    lines.push(`${sorted.length - shown.length} more open quests, /quests all lists every one`);
  }
  if (lines.length === 0) lines.push("No open quests, /quests all lists every one");
  const parts: string[] = [];
  let current = "";
  for (const text of lines) {
    if (current && current.length + text.length + 1 > PART) {
      parts.push(current);
      current = "";
    }
    current += (current ? "\n" : "") + text;
  }
  if (current) parts.push(current);
  return parts;
}

phoenix.commands.register({
  name: "quests",
  description: "Lists your open quests, or all of them with /quests all. ignore <id> and unignore <id> hide or show one",
  execute(args, ctx) {
    const [verb, id] = args.trim().split(/\s+/);
    if (verb === "ignore" || verb === "unignore") {
      if (!id || !/^\d+$/.test(id)) {
        ctx.reply(`Usage: /quests ${verb} <quest id>`);
        return;
      }
      const own = new Set(fromCommand());
      if (verb === "ignore") own.add(id);
      else own.delete(id);
      phoenix.storage.set("ignored", [...own]);
      const stuck = verb === "unignore" && fromSettings().includes(id);
      ctx.reply(
        stuck
          ? `Quest ${id} is also in Ignored quests in the plugin's settings, so remove it there too.`
          : `${verb === "ignore" ? "Ignoring" : "No longer ignoring"} quest ${id}. The quest page shows the change the next time it fetches quests.`,
      );
      return;
    }
    for (const part of list(verb === "all")) ctx.reply(part);
  },
});
