import test from 'node:test';
import assert from 'node:assert/strict';
import { relayState } from '../index.mjs';

const base = { request: 'Reserva la sala', delegateTool: 'pedir_ayuda', specialists: [{ id: 'w1', name: 'Investigador web', description: 'Busca' }] };
const failure = n => ({ name: 'leer', arguments: { n }, result: 'no existe', outcome: 'failed' });

test('the agent works alone, gets help when stuck and hands over once', () => {
  assert.deepEqual(relayState(base), { status: 'alone', offer: false });
  const steps = [failure(1), failure(2), failure(3)];
  const stuck = relayState({ ...base, steps });
  assert.equal(stuck.status, 'stuck'); assert.equal(stuck.offer, true);
  assert.match(stuck.instructions, /pedir_ayuda/); assert.match(stuck.handoff, /Reserva la sala[\s\S]*leer/);
  const recovered = [...steps, { name: 'leer', result: 'ok', outcome: 'done' }];
  assert.equal(relayState({ ...base, steps: recovered, previous: stuck }).offer, true);
  const used = relayState({ ...base, steps: [...recovered, { name: 'pedir_ayuda', outcome: 'delegated' }], previous: stuck });
  assert.equal(used.status, 'used'); assert.equal(used.offer, false);
});

test('what the person refuses does not count, and whoever asks for a specialist has them', () => {
  const steps = [1, 2, 3, 4, 5].map(n => ({ ...failure(n), outcome: 'refused' }));
  assert.equal(relayState({ ...base, steps }).status, 'alone');
  assert.equal(relayState({ ...base, request: 'Que lo haga un especialista', used: true }).status, 'asked');
  assert.equal(relayState({ ...base, specialists: [], steps: [1, 2, 3].map(failure) }).offer, false);
  assert.throws(() => relayState({ request: 'x' }), /INVALID_INPUT/);
});
