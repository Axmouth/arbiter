import type { ExecutableConfigSnapshotMeta, RunnerConfig } from '$types'

// Turns a runner configuration into label/value rows for display.
//
// Two shapes describe what a job runs: RunnerConfig on a job, and the snapshot a run keeps of
// the configuration it was started with. They share most fields; the snapshot adds resolved
// details such as environment names and database connection settings.

export type ConfigRow = { label: string; value: string; kind: 'text' | 'mono' | 'code' | 'tag' }

export type RunnerType = RunnerConfig['type']

export const runnerTypes: RunnerType[] = ['shell', 'http', 'pgSql', 'mySql', 'python', 'node']

// Runner types a worker can execute today. Jobs of other types can be stored, but their runs
// do not complete, and the job form says so.
export const implementedRunners: RunnerType[] = ['shell']

type NameMap = { [key in string]?: string } | null

export function runnerRows(config: RunnerConfig | ExecutableConfigSnapshotMeta): ConfigRow[] {
  const rows: ConfigRow[] = [{ label: 'Runner', value: config.type, kind: 'tag' }]

  const add = (label: string, value: string | number | null | undefined, kind: ConfigRow['kind'] = 'mono') => {
    if (value !== null && value !== undefined && value !== '') rows.push({ label, value: String(value), kind })
  }
  const timeout = (seconds: number | null) => add('Timeout', seconds === null ? null : `${seconds}s`)
  // Only the names of environment variables and headers are shown: their values can be secrets.
  const names = (label: string, map: NameMap | undefined) => add(label, Object.keys(map ?? {}).join(', '))

  switch (config.type) {
    case 'shell':
      add('Command', config.command, 'code')
      add('Working directory', config.workingDir)
      if ('env' in config) names('Environment', config.env)
      break
    case 'http':
      add('Method', config.method)
      add('URL', config.url)
      names('Headers', config.headers)
      add('Body', config.body, 'code')
      timeout(config.timeoutSec)
      break
    case 'pgSql':
    case 'mySql':
      if ('configId' in config) {
        add('Connection config', config.configId)
      } else {
        add('Host', `${config.host}:${config.port}`)
        add('Database', config.database)
        add('User', config.username)
      }
      add('Query', config.query, 'code')
      timeout(config.timeoutSec)
      break
    case 'node':
      add('Module', config.module)
      add('Function', config.functionName)
      timeout(config.timeoutSec)
      if ('env' in config) names('Environment', config.env)
      break
    case 'python':
      add('Module', config.module)
      add('Class', config.className)
      timeout(config.timeoutSec)
      if ('env' in config) names('Environment', config.env)
      break
  }
  return rows
}
