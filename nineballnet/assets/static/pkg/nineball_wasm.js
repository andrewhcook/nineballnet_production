/* @ts-self-types="./nineball_wasm.d.ts" */
import * as wasm from "./nineball_wasm_bg.wasm";
import { __wbg_set_wasm } from "./nineball_wasm_bg.js";

__wbg_set_wasm(wasm);
wasm.__wbindgen_start();
export {
    load_tactic_json, reset_tactic, run_game, run_tactics_engine
} from "./nineball_wasm_bg.js";
