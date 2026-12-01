// The API's data types, as the rest of the app imports them (through the "$types" alias).
//
// They are generated from the Rust code by ts-rs into src/backend-types
// ("cargo test export_bindings"; the target is set in .cargo/config.toml). Nothing in that
// folder is written by hand. This module re-exports the types the app uses and corrects the
// ones whose generated form does not match what arrives over JSON.

import type { LogChunk as GeneratedLogChunk } from '../backend-types/LogChunk'
import type { LogSize as GeneratedLogSize } from '../backend-types/LogSize'

export type { ApiResponse } from '../backend-types/ApiResponse'
export type { BackoffStrategy } from '../backend-types/BackoffStrategy'
export type { CreateDbConfigRequest } from '../backend-types/CreateDbConfigRequest'
export type { CreateJobRequest } from '../backend-types/CreateJobRequest'
export type { CreateSecretRequest } from '../backend-types/CreateSecretRequest'
export type { CreateTenantRequest } from '../backend-types/CreateTenantRequest'
export type { CreateUserRequest } from '../backend-types/CreateUserRequest'
export type { CronPreview } from '../backend-types/CronPreview'
export type { DbEngine } from '../backend-types/DbEngine'
export type { ExecutableConfigSnapshot } from '../backend-types/ExecutableConfigSnapshot'
export type { ExecutableConfigSnapshotMeta } from '../backend-types/ExecutableConfigSnapshotMeta'
export type { JobRun } from '../backend-types/JobRun'
export type { JobRunState } from '../backend-types/JobRunState'
export type { JobSpec } from '../backend-types/JobSpec'
export type { ListRunsQuery } from '../backend-types/ListRunsQuery'
export type { LogStream } from '../backend-types/LogStream'
export type { MisfirePolicy } from '../backend-types/MisfirePolicy'
export type { NodeKeyResponse } from '../backend-types/NodeKeyResponse'
export type { ResultStatus } from '../backend-types/ResultStatus'
export type { RunCounts } from '../backend-types/RunCounts'
export type { RunCountsQuery } from '../backend-types/RunCountsQuery'
export type { RetryConfig } from '../backend-types/RetryConfig'
export type { RotateKekResponse } from '../backend-types/RotateKekResponse'
export type { RunnerConfig } from '../backend-types/RunnerConfig'
export type { SecretMetaResponse } from '../backend-types/SecretMetaResponse'
export type { SharedDbConfig } from '../backend-types/SharedDbConfig'
export type { Tenant } from '../backend-types/Tenant'
export type { UpdateDbConfigRequest } from '../backend-types/UpdateDbConfigRequest'
export type { UpdateJobRequest } from '../backend-types/UpdateJobRequest'
export type { UpdateUserRequest } from '../backend-types/UpdateUserRequest'
export type { User } from '../backend-types/User'
export type { UserRole } from '../backend-types/UserRole'
export type { WorkerRecord } from '../backend-types/WorkerRecord'
export type { CreateNotificationRuleRequest } from '../backend-types/CreateNotificationRuleRequest'
export type { DeliveryState } from '../backend-types/DeliveryState'
export type { EventKind } from '../backend-types/EventKind'
export type { EventPayload } from '../backend-types/EventPayload'
export type { NotificationDelivery } from '../backend-types/NotificationDelivery'
export type { NodesOverview } from '../backend-types/NodesOverview'
export type { NotificationRule } from '../backend-types/NotificationRule'
export type { UpdateNotificationRuleRequest } from '../backend-types/UpdateNotificationRuleRequest'

// ts-rs maps Rust's 64-bit integers to bigint, but they travel as plain JSON numbers and
// JSON.parse yields number. The values here (chunk sequence numbers, byte counts) stay far
// below the point where a number loses precision, so they are typed as what actually arrives.
type Numeric<T> = { [K in keyof T]: T[K] extends bigint ? number : T[K] extends bigint | null ? number | null : T[K] }

export type LogChunk = Numeric<GeneratedLogChunk>
export type LogSize = Numeric<GeneratedLogSize>
export type RunLogPage = { chunks: LogChunk[]; size: LogSize }
