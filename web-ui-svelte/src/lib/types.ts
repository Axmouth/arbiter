// The API's data types, as the rest of the app imports them (through the "$types" alias).
//
// They are generated from the Rust code by ts-rs into web-ui/src/backend-types
// ("cargo test export_bindings"). This module re-exports the ones the app uses, straight from
// the generated files, so it does not depend on that folder's hand-kept index.

import type { LogChunk as GeneratedLogChunk } from '../../../web-ui/src/backend-types/LogChunk'
import type { LogSize as GeneratedLogSize } from '../../../web-ui/src/backend-types/LogSize'

export type { ApiResponse } from '../../../web-ui/src/backend-types/ApiResponse'
export type { BackoffStrategy } from '../../../web-ui/src/backend-types/BackoffStrategy'
export type { CreateDbConfigRequest } from '../../../web-ui/src/backend-types/CreateDbConfigRequest'
export type { CreateJobRequest } from '../../../web-ui/src/backend-types/CreateJobRequest'
export type { CreateSecretRequest } from '../../../web-ui/src/backend-types/CreateSecretRequest'
export type { CreateTenantRequest } from '../../../web-ui/src/backend-types/CreateTenantRequest'
export type { CreateUserRequest } from '../../../web-ui/src/backend-types/CreateUserRequest'
export type { CronPreview } from '../../../web-ui/src/backend-types/CronPreview'
export type { DbEngine } from '../../../web-ui/src/backend-types/DbEngine'
export type { ExecutableConfigSnapshot } from '../../../web-ui/src/backend-types/ExecutableConfigSnapshot'
export type { ExecutableConfigSnapshotMeta } from '../../../web-ui/src/backend-types/ExecutableConfigSnapshotMeta'
export type { JobRun } from '../../../web-ui/src/backend-types/JobRun'
export type { JobRunState } from '../../../web-ui/src/backend-types/JobRunState'
export type { JobSpec } from '../../../web-ui/src/backend-types/JobSpec'
export type { ListRunsQuery } from '../../../web-ui/src/backend-types/ListRunsQuery'
export type { LogStream } from '../../../web-ui/src/backend-types/LogStream'
export type { MisfirePolicy } from '../../../web-ui/src/backend-types/MisfirePolicy'
export type { NodeKeyResponse } from '../../../web-ui/src/backend-types/NodeKeyResponse'
export type { ResultStatus } from '../../../web-ui/src/backend-types/ResultStatus'
export type { RunCounts } from '../../../web-ui/src/backend-types/RunCounts'
export type { RunCountsQuery } from '../../../web-ui/src/backend-types/RunCountsQuery'
export type { RetryConfig } from '../../../web-ui/src/backend-types/RetryConfig'
export type { RotateKekResponse } from '../../../web-ui/src/backend-types/RotateKekResponse'
export type { RunnerConfig } from '../../../web-ui/src/backend-types/RunnerConfig'
export type { SecretMetaResponse } from '../../../web-ui/src/backend-types/SecretMetaResponse'
export type { SharedDbConfig } from '../../../web-ui/src/backend-types/SharedDbConfig'
export type { Tenant } from '../../../web-ui/src/backend-types/Tenant'
export type { UpdateDbConfigRequest } from '../../../web-ui/src/backend-types/UpdateDbConfigRequest'
export type { UpdateJobRequest } from '../../../web-ui/src/backend-types/UpdateJobRequest'
export type { UpdateUserRequest } from '../../../web-ui/src/backend-types/UpdateUserRequest'
export type { User } from '../../../web-ui/src/backend-types/User'
export type { UserRole } from '../../../web-ui/src/backend-types/UserRole'
export type { WorkerRecord } from '../../../web-ui/src/backend-types/WorkerRecord'

// ts-rs maps Rust's 64-bit integers to bigint, but they travel as plain JSON numbers and
// JSON.parse yields number. The values here (chunk sequence numbers, byte counts) stay far
// below the point where a number loses precision, so they are typed as what actually arrives.
type Numeric<T> = { [K in keyof T]: T[K] extends bigint ? number : T[K] extends bigint | null ? number | null : T[K] }

export type LogChunk = Numeric<GeneratedLogChunk>
export type LogSize = Numeric<GeneratedLogSize>
export type RunLogPage = { chunks: LogChunk[]; size: LogSize }
