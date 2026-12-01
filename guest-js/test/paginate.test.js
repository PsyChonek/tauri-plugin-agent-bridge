import assert from 'node:assert/strict'
import { test } from 'node:test'

import { paginate } from '../dist-js/index.js'

const numbers = Array.from({ length: 10 }, (_, i) => i)

test('first page uses the default limit and returns a cursor', () => {
  const page = paginate(numbers, {}, { defaultLimit: 4 })
  assert.deepEqual(page, { items: [0, 1, 2, 3], total: 10, next_cursor: '4' })
})

test('the cursor continues where the previous page ended', () => {
  const page = paginate(numbers, { cursor: '8', limit: 4 })
  assert.deepEqual(page, { items: [8, 9], total: 10, next_cursor: null })
})

test('limits are clamped', () => {
  assert.equal(paginate(numbers, { limit: 0 }).items.length, 1)
  assert.equal(paginate(numbers, { limit: 100 }, { maxLimit: 3 }).items.length, 3)
})

test('invalid cursors throw a message for the model', () => {
  assert.throws(() => paginate(numbers, { cursor: 'abc' }), /Invalid cursor "abc"/)
  assert.throws(() => paginate(numbers, { cursor: '-1' }), /Invalid cursor/)
})
