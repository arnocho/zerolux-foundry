// The shapes the console reads, taken from the two API descriptions in api/. Nothing here is written by hand.
// First the operations the engine serves from the API description (api/openapi.json):
// when a field changes there, `npm run api:types` then `npm run build` says where.
import type { paths as added } from './foundry';
import type { paths } from './schema';

type Get<P extends keyof paths> = paths[P] extends {
  get: { responses: { 200: { content: { 'application/json': infer R } } } };
}
  ? R
  : never;
type Post<P extends keyof paths> = paths[P] extends {
  post: { responses: { 200: { content: { 'application/json': infer R } } } };
}
  ? R
  : never;
type Body<P extends keyof paths> = paths[P] extends {
  post: { requestBody?: { content: { 'application/json': infer B } } };
}
  ? B
  : never;

export type Codebase = Get<'/api/codebases'>[number];
export type PackGraph = Get<'/api/packs/{pack}/graph'>;
export type ItemsWindow = Get<'/api/items/window'>;
export type ApiItem = ItemsWindow['items'][number];
export type ApiRun = ApiItem['runs'][number];
export type ForgeSubjects = Get<'/api/forge/subjects'>;
/** A run with every event the engine recorded on it: the steps it went through, their figures, what it stored on the forge. */
export type RunDetail = Get<'/api/workflows/runs/{runId}'>;
export type RunEvent = RunDetail['events'][number];
/** What the agents of a run streamed while they worked: their words, the tools they used, step by step. */
export type ProviderEventsRead = Get<'/api/workflows/runs/{runId}/provider-events'>;
export type ProviderEvent = ProviderEventsRead['events'][number];

export type AttentionAnswer = Get<'/api/runs/attention'>;
export type AttentionList = Extract<AttentionAnswer, { items: unknown }>;
export type AttentionItem = AttentionList['items'][number];
/** A question an agent asks, with the answers it accepts. */
export type Ask = Extract<AttentionItem, { kind: 'attention' }>;

export type AnswerBody = Body<'/api/attention/answer'>;
export type AnswerResult = Post<'/api/attention/answer'>;
export type EndBody = Body<'/api/items/ends'>;
export type RunActionResult = Post<'/api/workflows/runs/{runId}/resume'>;
/** A repository to register, and the project the engine answers with: the one it made, or the one it already had. */
export type AddCodebaseBody = Body<'/api/codebases'>;
export type AddedCodebase = Post<'/api/codebases'>;

// What the engine adds (holds, rights, identities, quality), taken from its own description (api/foundry.openapi.json).
// Nothing here is written by hand either: `npm run api:types:foundry` then `npm run build` says where a field changed.
type Answer<Op> = Op extends { responses: { 200: { content: { 'application/json': infer R } } } } ? R : never;
type Sent<Op> = Op extends { requestBody?: { content: { 'application/json': infer B } } } ? B : never;

/** The holds in force and the starts that wait behind them. */
export type Holds = Answer<added['/api/holds']['get']>;
export type Hold = Holds['holds'][number];
export type HeldStart = Holds['held'][number];
export type HoldBody = Sent<added['/api/holds']['post']>;
export type HoldSet = Answer<added['/api/holds']['post']>;
export type HoldLifted = Answer<added['/api/holds/{id}']['delete']>;

/** What each step of a project's workflows may do. */
export type Rights = Answer<added['/api/rights']['get']>;
export type WorkflowRights = Rights['workflows'][number];
export type NodeRights = WorkflowRights['nodes'][number];

/** The identities a project declares: never a secret value. */
export type Identities = Answer<added['/api/identities']['get']>;
export type Identity = Identities['identities'][number];

/** The figures of the factory's quality program. */
export type Quality = Answer<added['/api/quality']['get']>;
export type QualityFigure = Quality['approvals']['reverted'];
