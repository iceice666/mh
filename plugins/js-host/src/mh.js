// The module `mh`. Its types are in `js/types/index.d.ts`.
export const reject = (reason) => ({ [Symbol.for("mh.reject")]: String(reason) });
export const approve = (event) => ({ [Symbol.for("mh.approve")]: event });
