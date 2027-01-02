// Runtime compatibility shims for older Android System WebView (Chromium 110–127)
// and older WKWebView builds before ES2024/ES2025 standard library methods shipped.

type PromiseConstructorWithExtras = Omit<PromiseConstructor, "try" | "withResolvers"> & {
  try?: <T, Args extends unknown[]>(fn: (...args: Args) => T | PromiseLike<T>, ...args: Args) => Promise<Awaited<T>>
  withResolvers?: <T>() => {
    promise: Promise<T>
    resolve: (value: T | PromiseLike<T>) => void
    reject: (reason?: unknown) => void
  }
}

type ObjectConstructorWithGroupBy = Omit<ObjectConstructor, "groupBy"> & {
  groupBy?: <K extends PropertyKey, T>(items: Iterable<T>, keySelector: (item: T, index: number) => K) => Partial<Record<K, T[]>>
}

type MapConstructorWithGroupBy = Omit<MapConstructor, "groupBy"> & {
  groupBy?: <K, T>(items: Iterable<T>, keySelector: (item: T, index: number) => K) => Map<K, T[]>
}

type RegExpConstructorWithEscape = Omit<RegExpConstructor, "escape"> & {
  escape?: (input: string) => string
}

const PromiseCtor = Promise as PromiseConstructorWithExtras
if (typeof PromiseCtor.try !== "function") {
  PromiseCtor.try = function promiseTry<T, Args extends unknown[]>(
    fn: (...args: Args) => T | PromiseLike<T>,
    ...args: Args
  ): Promise<Awaited<T>> {
    return new Promise<unknown>((resolve) => {
      resolve(fn(...args))
    }) as Promise<Awaited<T>>
  }
}

if (typeof PromiseCtor.withResolvers !== "function") {
  PromiseCtor.withResolvers = function promiseWithResolvers<T>() {
    let resolve!: (value: T | PromiseLike<T>) => void
    let reject!: (reason?: unknown) => void
    const promise = new Promise<T>((res, rej) => {
      resolve = res
      reject = rej
    })
    return { promise, resolve, reject }
  }
}

const ObjectCtor = Object as ObjectConstructorWithGroupBy
if (typeof ObjectCtor.groupBy !== "function") {
  ObjectCtor.groupBy = function objectGroupBy<K extends PropertyKey, T>(
    items: Iterable<T>,
    keySelector: (item: T, index: number) => K,
  ): Partial<Record<K, T[]>> {
    const out = Object.create(null) as Record<PropertyKey, T[]>
    let idx = 0
    for (const item of items) {
      const key = keySelector(item, idx++)
      const bucket = out[key]
      if (bucket) {
        bucket.push(item)
        continue
      }
      out[key] = [item]
    }
    return out as Partial<Record<K, T[]>>
  }
}

const MapCtor = Map as MapConstructorWithGroupBy
if (typeof MapCtor.groupBy !== "function") {
  MapCtor.groupBy = function mapGroupBy<K, T>(
    items: Iterable<T>,
    keySelector: (item: T, index: number) => K,
  ): Map<K, T[]> {
    const out = new Map<K, T[]>()
    let idx = 0
    for (const item of items) {
      const key = keySelector(item, idx++)
      const bucket = out.get(key)
      if (bucket) {
        bucket.push(item)
        continue
      }
      out.set(key, [item])
    }
    return out
  }
}

const RegExpCtor = RegExp as RegExpConstructorWithEscape
if (typeof RegExpCtor.escape !== "function") {
  RegExpCtor.escape = function regExpEscape(input: string): string {
    if (typeof input !== "string") {
      throw new TypeError("RegExp.escape requires a string argument")
    }
    return input.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&")
  }
}
