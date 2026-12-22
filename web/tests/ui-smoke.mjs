// Prueba de humo de la interfaz: abre la pagina en un Edge sin ventana, la usa
// como una persona (cambia de seccion, toca los controles, simula eventos del
// servidor) y comprueba lo que se ve y lo que se enviaria.
//
//   node web/tests/ui-smoke.mjs <url con token> [ruta de msedge.exe]
//
// Lo normal es lanzarla con install\probar-interfaz.ps1, que prepara un entorno
// de prueba, arranca el servidor y la ejecuta. Sale con codigo 1 si algo falla.

import { spawn } from 'node:child_process';

const [, , url, edge = 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe'] = process.argv;
if (!url) { console.error('Falta la direccion (con ?t=token).'); process.exit(2); }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const profile = (process.env.TEMP || '.') + '\\vs-ui-smoke-' + Date.now();
const browser = spawn(edge, [
  '--headless=new', '--remote-debugging-port=9334', `--user-data-dir=${profile}`,
  '--hide-scrollbars', '--disable-gpu', '--no-first-run', 'about:blank',
], { stdio: 'ignore' });

let targets;
for (let i = 0; i < 60; i++) {
  try { targets = await (await fetch('http://127.0.0.1:9334/json')).json(); if (targets.length) break; } catch {}
  await sleep(250);
}
const ws = new WebSocket(targets.find((t) => t.type === 'page').webSocketDebuggerUrl);
await new Promise((r) => (ws.onopen = r));
let id = 0;
const pending = new Map();
const consoleErrors = [];
ws.onmessage = (m) => {
  const d = JSON.parse(m.data);
  if (d.id && pending.has(d.id)) { pending.get(d.id)(d); pending.delete(d.id); }
  if (d.method === 'Runtime.exceptionThrown') consoleErrors.push(d.params.exceptionDetails.exception?.description || d.params.exceptionDetails.text);
  if (d.method === 'Runtime.consoleAPICalled' && d.params.type === 'error') consoleErrors.push(d.params.args.map((a) => a.value || a.description).join(' '));
};
const send = (method, params = {}) => new Promise((res) => { const n = ++id; pending.set(n, res); ws.send(JSON.stringify({ id: n, method, params })); });
const run = async (expression) => {
  const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (r.result?.exceptionDetails) throw new Error(r.result.exceptionDetails.exception?.description || 'error en la pagina');
  return r.result?.result?.value;
};

await send('Runtime.enable');
await send('Page.enable');
await send('Emulation.setDeviceMetricsOverride', { width: 1360, height: 880, deviceScaleFactor: 1, mobile: false });
await send('Page.navigate', { url });
await sleep(3000);

const results = [];
const check = (name, ok, detail = '') => { results.push({ name, ok: !!ok, detail }); };

// ------------------------------------------------------------ carga y secciones
check('la pagina carga y tiene titulo', (await run('document.title')) === 'Viral Shorts');
for (const view of ['crear', 'trabajo', 'biblioteca', 'ajustes']) {
  const ok = await run(`(() => { go(${JSON.stringify(view)}); return !document.getElementById("view-${view}").hidden &&
    document.querySelector('.nav-item[data-view="${view}"]').getAttribute("aria-current") === "page"; })()`);
  check(`se abre la seccion ${view}`, ok);
}
check('el editor no sale en el menu hasta que hay algo que editar', await run(`$("nav-editor").hidden`));
await run('go("crear")');

// ------------------------------------------------------------ composicion, formato, estilos
const look = await run(`(async () => {
  const click = (sel) => document.querySelector(sel).click();
  const out = {};
  click('input[name="comp"][value="center"]');
  out.centro = $("screen").classList.contains("mode-center") && $("comp-stack").hidden;
  click('input[name="comp"][value="full"]');
  out.completo = $("screen").classList.contains("mode-full");
  click('input[name="comp"][value="stack"]');
  click('input[name="ratio"][value="60"]');
  out.ratio = $("screen").style.getPropertyValue("--top") === "60%";
  $("comp-swap").click();
  out.swap = $("screen").classList.contains("swap");
  $("comp-swap").click();
  click('input[name="fmt"][value="1:1"]');
  const phone = $("phone").getBoundingClientRect(), column = $("phone").parentElement.getBoundingClientRect();
  out.formato = Math.abs(phone.width - phone.height) < 2 && phone.left >= column.left - 1 && phone.right <= column.right + 1;
  click('input[name="fmt"][value="9:16"]');
  for (const style of ["box", "marker", "neon", "minimal", "classic"]) {
    click('input[name="sstyle"][value="' + style + '"]');
    out["estilo_" + style] = $("ph_sub").classList.contains("s-" + style);
  }
  return out;
})()`);
check('composicion en el centro', look.centro);
check('composicion a pantalla completa', look.completo);
check('reparto 60 %', look.ratio);
check('pódcast abajo', look.swap);
check('en 1:1 el monitor es cuadrado y cabe en su columna', look.formato);
for (const style of ['box', 'marker', 'neon', 'minimal', 'classic']) check(`estilo ${style} en el monitor`, look['estilo_' + style]);

// ------------------------------------------------------------ novedades 1.11
const nuevo = await run(`(async () => {
  const out = {};
  document.querySelector('[data-tpl="streamer"]').click();
  $("background").value = "fondo.mp4";
  out.streamer = $("st_layout").value === "stream" && $("screen").classList.contains("mode-stream")
    && $("step-2").hidden && collect(false).background === "" && !$("comp-stream").hidden && !$("comp-stack").hidden;
  $("background").value = "";
  document.querySelector('[data-tpl="clasico"]').click();
  // El gancho: en «Dividido» va en la costura; a mano, donde se diga.
  out.ganchoAuto = $("ph_hook").style.top === "42%";
  $("st_hookpos").value = "bottom"; $("st_hookpos").dispatchEvent(new Event("input"));
  out.ganchoAbajo = $("ph_hook").style.top === "74%" && collect(false).style.hook_pos === "bottom";
  $("st_hookpos").value = "auto"; $("st_hookpos").dispatchEvent(new Event("input"));
  $("fx-trim").click();
  out.recorte = collect(false).style.trim_burned === "false";
  $("fx-trim").click();
  // IA local: los campos salen solo si se elige.
  out.llmOculto = $("llm-local").hidden;
  $("st_llmprov").value = "local"; $("st_llmprov").dispatchEvent(new Event("change"));
  out.llmLocal = !$("llm-local").hidden && collect(false).style.llm_provider === "local";
  $("st_llmprov").value = "claude"; $("st_llmprov").dispatchEvent(new Event("change"));
  // Programar varios: se eligen cuales, con su fecha.
  const items = Array.from({ length: 8 }, (_, i) => ({ id: "r/short_" + i + ".mp4", titulo: "Short " + i }));
  openYtPlan(items, true);
  out.programarLista = $("yp-list").children.length === 8 && $("yp-list").querySelectorAll("input:checked").length === 6
    && $("yp-go").textContent === "Programar 6 shorts" && $("yp-list").querySelector(".when").textContent.length > 4;
  $("yp-list").querySelector("input").click();
  out.programarQuita = $("yp-go").textContent === "Programar 5 shorts";
  document.querySelector('.yp-quick [data-every="12"]').click();
  out.programarRitmo = $("yp-unit").value === "1" && $("yp-every").value === "12";
  closeYtPlan();
  // Editor: elegir la parte arrastrando sobre las palabras.
  ED.mode = "retoque";
  ED.rt = { id: "x", words: ["hola", "esto", "es", "una", "prueba"].map((text, i) => ({ text, start: i, end: i + 0.8 })), blocks: [], now: -1 };
  ED.sel = [0, 1];
  edPaintWords();
  const words = $("ed-words-text").querySelectorAll(".ed-w");
  out.palabras = !$("ed-words").hidden && words.length === 5 && words[0].classList.contains("in") && !words[2].classList.contains("in");
  words[1].dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
  words[3].dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
  document.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));
  out.arrastre = Math.abs(ED.sel[0] - 0.95) < 0.01 && Math.abs(ED.sel[1] - 3.9) < 0.01;
  ED.mode = "trozos"; ED.rt = null; ED.sel = null;
  edPaintWords();
  out.palabrasFuera = $("ed-words").hidden;
  return out;
})()`);
check('plantilla Streamer: facecam arriba y sin video de fondo', nuevo.streamer);
check('el gancho va en la costura con «Dividido»', nuevo.ganchoAuto);
check('el gancho se puede poner abajo', nuevo.ganchoAbajo);
check('se puede apagar el recorte de subtitulos pegados', nuevo.recorte);
check('los ajustes del modelo local salen solo al elegirlo', nuevo.llmOculto && nuevo.llmLocal);
check('programar varios: se eligen cuales, con su fecha', nuevo.programarLista && nuevo.programarQuita && nuevo.programarRitmo);
check('el editor ensena las palabras y marca la parte elegida', nuevo.palabras && nuevo.palabrasFuera);
check('arrastrar sobre las palabras elige la parte', nuevo.arrastre);

// ------------------------------------------------------------ lo que se envia al servidor
const sent = await run(`(() => {
  document.querySelector('input[name="comp"][value="center"]').click();
  document.querySelector('input[name="fmt"][value="4:5"]').click();
  document.querySelector('input[name="sstyle"][value="marker"]').click();
  $("st_handle").value = "@prueba"; $("st_handle").dispatchEvent(new Event("input", { bubbles: true }));
  $("bar-on").click(); $("fx-sfx").click(); $("fx-beep").click(); $("fx-end").click();
  $("st_bgstart").value = "random"; $("st_bgblur").value = 40; $("st_bgdim").value = 25; $("st_bgspeed").value = 1.5;
  $("st_refine").value = "large-v3-turbo";
  const form = collect(true);
  return { review: form.review, style: form.style };
})()`);
const st = sent.style;
check('la revision se pide con review:true', sent.review === true);
check('se envia la composicion y el formato', st.layout_mode === 'center' && st.format === '4:5');
check('se envia la plantilla de subtitulos', st.sub_style === 'marker');
check('se envia el usuario del canal', st.handle === '@prueba');
check('se envian barra, efectos y pantalla final', st.bar === 'true' && st.sfx === 'true' && st.censor_beep === 'true' && st.endcard === 'true');
check('el fondo se envia en sus unidades (0..1)', st.bg_start === 'random' && st.bg_blur === 0.4 && st.bg_dim === 0.25 && st.bg_speed === '1.5');
check('el modelo de afinado se envia', st.refine === 'large-v3-turbo');
// volver a lo de serie para no ensuciar lo que sigue
await run(`(() => {
  document.querySelector('input[name="comp"][value="stack"]').click();
  document.querySelector('input[name="fmt"][value="9:16"]').click();
  document.querySelector('input[name="sstyle"][value="classic"]').click();
  $("st_handle").value = ""; $("bar-on").click(); $("fx-sfx").click(); $("fx-beep").click(); $("fx-end").click();
  $("st_bgstart").value = "sequence"; $("st_bgblur").value = 0; $("st_bgdim").value = 0; $("st_bgspeed").value = 1;
  $("st_refine").value = ""; afterLook(); 0;
})()`);

// ------------------------------------------------------------ pasos, plantillas y resumenes
const pasos = await run(`(async () => {
  const out = {};
  out.opcionesPlegadas = !$("more-look").open && !$("more-text").open;
  out.pasosAVista = [$("podcast"), $("templates"), $("clips")].every(el => el.getBoundingClientRect().width > 0);
  showTab("aspecto");
  out.abreAspecto = $("more-look").open;
  $("background").value = "fondo.mp4";
  document.querySelector('[data-tpl="encajar"]').click();
  out.sinFondo = $("step-2").hidden && $("chk-bg").hidden && collect(false).background === "" && collect(false).style.layout_mode === "fit";
  $("background").value = "";
  document.querySelector('[data-tpl="neon"]').click();
  out.plantilla = $("st_layout").value === "center" && $("st_sstyle").value === "neon" && $("st_sfx").value === "true";
  out.plantillaMarcada = document.querySelector('[data-tpl="neon"]').classList.contains("on") && !document.querySelector('[data-tpl="clasico"]').classList.contains("on");
  out.resumenComp = $("sum-comp").textContent;
  out.resumenSubs = $("sum-subs").textContent;
  out.resumenExtras = $("sum-extras").textContent;
  document.querySelector('input[name="sstyle"][value="box"]').click();
  out.sinPlantillaAlTocar = !document.querySelector("[data-tpl].on");
  document.querySelector('[data-tpl="clasico"]').click();
  out.vuelveAlClasico = $("st_layout").value === "stack" && $("st_sstyle").value === "classic" && $("st_bar").value === "false";
  // Acordeon: abrir una seccion cierra la otra
  $("acc-comp").open = true; $("acc-subs").open = true;
  await new Promise(r => setTimeout(r, 200));
  out.acordeon = !$("acc-comp").open && $("acc-subs").open;
  $("acc-subs").open = false;
  $("more-look").open = false;
  return out;
})()`);
check('al abrir, los tres pasos estan a la vista y lo demas plegado', pasos.opcionesPlegadas && pasos.pasosAVista);
check('el aspecto se puede desplegar', pasos.abreAspecto);
check('sin composicion que lo use, el fondo ni se pide ni se envia', pasos.sinFondo);
check('una plantilla cambia todo el aspecto de un clic', pasos.plantilla && pasos.plantillaMarcada);
check('cada seccion resume lo elegido', pasos.resumenComp === 'Franja central · 9:16' && pasos.resumenSubs.startsWith('Neón') && pasos.resumenExtras.includes('whoosh'), `${pasos.resumenComp} | ${pasos.resumenSubs} | ${pasos.resumenExtras}`);
check('tocar un ajuste desmarca la plantilla', pasos.sinPlantillaAlTocar);
check('la plantilla Clasico devuelve lo de serie', pasos.vuelveAlClasico);
check('el acordeon abre una seccion y cierra la otra', pasos.acordeon);

// ------------------------------------------------------------ ajustes guardados (contra el servidor de verdad)
const profiles = await run(`(async () => {
  const out = {};
  setClips(7);
  $("profile-save").click(); $("profile-name").value = "Perfil de prueba"; $("profile-ok").click();
  await new Promise(r => setTimeout(r, 700));
  out.guardado = [...$("profile").options].some(o => o.value === "Perfil de prueba");
  setClips(2);
  $("profile").value = "Perfil de prueba"; $("profile").dispatchEvent(new Event("change"));
  out.aplicado = $("clips").value === "7";
  $("profile-del").click();
  await new Promise(r => setTimeout(r, 700));
  out.borrado = ![...$("profile").options].some(o => o.value === "Perfil de prueba");
  setClips(3);
  return out;
})()`);
check('unos ajustes se guardan, se aplican y se borran', profiles.guardado && profiles.aplicado && profiles.borrado);

// ------------------------------------------------------------ revision de momentos (edicion por clip)
const review = await run(`(async () => {
  const fire = (e) => events.onmessage({ data: JSON.stringify(e) });
  fire({ type: "job", status: "done" });
  fire({ type: "plan", ruta: "no-existe.json", clips: [
    { n: 1, seleccionado: true, titulo: "Uno", gancho: "G", hashtags: ["#a"], motivo: "m", texto: "t", palabras: "hola esto es una prueba", marca: "01:00", duracion: 30, puntuacion: 0.9, recorte: { inicio: 0, fin: 0 }, editado: false, estilo: "" },
    { n: 2, seleccionado: false, titulo: "Dos", gancho: "G2", hashtags: [], motivo: "", texto: "t2", palabras: "otro texto", marca: "02:00", duracion: 28, puntuacion: 0.7, recorte: { inicio: 4, fin: 2 }, editado: true, estilo: "neon" },
  ] });
  await new Promise(r => setTimeout(r, 300));
  const card = (n) => document.querySelector('.review[data-n="' + n + '"]');
  const out = {};
  out.tarjetas = document.querySelectorAll(".review").length;
  out.textarea = card(1).querySelector('[data-role="palabras"]').value;
  out.recorteDos = [card(2).querySelector('[data-role="trim-start"]').value, card(2).querySelector('[data-role="trim-end"]').value];
  out.estiloDos = card(2).querySelector('[data-role="estilo"]').value;
  out.restaurar = !!card(2).querySelector('[data-role="restore"]') && !card(1).querySelector('[data-role="restore"]');
  out.desmarcada = card(2).classList.contains("off");
  // Si no se toca nada, no se manda texto; si se toca, si.
  const antes = reviewChanges();
  out.sinTexto = antes[0].texto_palabras === undefined;
  card(1).querySelector('[data-role="palabras"]').value = "hola esto es OTRA prueba";
  out.conTexto = reviewChanges()[0].texto_palabras === "hola esto es OTRA prueba";
  // Un cambio de recorte no manda el texto (ya no corresponde al tramo).
  card(1).querySelector('[data-role="trim-start"]').value = 3;
  out.recorteSinTexto = reviewChanges()[0].texto_palabras === undefined && reviewChanges()[0].recorte.inicio === 3;
  return out;
})()`);
check('la revision pinta una tarjeta por momento', review.tarjetas === 2);
check('el texto de los subtitulos se puede editar', review.textarea === 'hola esto es una prueba');
check('el recorte y el estilo de un clip editado se muestran', review.recorteDos?.join(',') === '4,2' && review.estiloDos === 'neon');
check('solo el clip editado ofrece deshacer', review.restaurar);
check('un momento sin marcar se ve apagado', review.desmarcada);
check('el texto solo se envia si se ha tocado', review.sinTexto && review.conTexto);
check('al recortar no se envia el texto', review.recorteSinTexto);

// ------------------------------------------------------------ aviso de version y cola
const misc = await run(`(() => {
  const out = {};
  const notes = "- **Uno** con \\\`codigo\\\`\\r\\n  partido en dos lineas\\n- Dos";
  renderUpdate({ current: "1.0.0", available: { version: "9.9.9", notes }, phase: "" });
  out.lista = document.querySelectorAll("#upd li").length === 2;
  out.negrita = !!document.querySelector("#upd li b");
  out.unida = document.querySelector("#upd li").textContent.includes("codigo partido en dos lineas");
  out.boton = !!document.getElementById("upd-go");
  clearBanner($("upd"));
  events.onmessage({ data: JSON.stringify({ type: "job", status: "running" }) });
  events.onmessage({ data: JSON.stringify({ type: "queue", queue: [{ n: 1, podcast: "a", clips: 1 }, { n: 2, podcast: "b", clips: 2 }] }) });
  const botones = [...document.querySelectorAll("#queue-list .ops button")];
  out.cola = botones.length === 6 && botones[0].disabled && botones[4].disabled && !botones[1].disabled;
  out.saltar = !$("skip-row").hidden;
  events.onmessage({ data: JSON.stringify({ type: "texto", t: 75, texto: "una frase de prueba" }) });
  out.directo = !$("live-text").hidden && $("live-lines").textContent.includes("1:15") && $("live-lines").textContent.includes("una frase");
  events.onmessage({ data: JSON.stringify({ type: "queue", queue: [] }) });
  events.onmessage({ data: JSON.stringify({ type: "job", status: "done" }) });
  return out;
})()`);
check('las notas de version salen como lista con negrita', misc.lista && misc.negrita && misc.unida && misc.boton);
check('la cola se puede reordenar y saltar', misc.cola && misc.saltar);
check('la transcripcion en directo se pinta con su minuto', misc.directo);

// ------------------------------------------------------------ errores que contaron los usuarios (1.12)
const arreglos = await run(`(async () => {
  const out = {};
  const wait = (ms) => new Promise(r => setTimeout(r, ms));
  const realPost = post;
  const calls = [];
  let answer = async () => ({ ok: true });
  post = async (path, body) => { calls.push({ path, body }); return answer(path, body); };
  try {
    // Dos podcasts descargados comparten ruta: el segundo no hereda los trozos del primero.
    localStorage.removeItem("viralshorts.trozos");
    const ruta = "C:/datos/work/podcast.mp4";
    await openEditor({ ruta, origen: "https://youtu.be/AAAAAAAAAAA", titulo: "A", duracion: 100 });
    ED.trozos = [[10, 40]]; edSave();
    const antes = edVideo.src;
    await openEditor({ ruta, origen: "https://youtu.be/BBBBBBBBBBB", titulo: "B", duracion: 200 });
    out.otroPodcast = ED.trozos.length === 0 && ED.dur === 200 && edVideo.src !== antes;
    await openEditor({ ruta, origen: "https://youtu.be/AAAAAAAAAAA", titulo: "A", duracion: 100 });
    out.vuelveAlPrimero = JSON.stringify(ED.trozos) === "[[10,40]]";

    // Montar no olvida los trozos hasta que salen bien.
    calls.length = 0;
    MODELS = [];
    await edRender();
    out.montaTrozos = calls.some(c => c.path === "/api/run" && c.body.moments.length === 1);
    out.sinPerderlos = !!localStorage.getItem("viralshorts.trozos");
    const fire = (e) => events.onmessage({ data: JSON.stringify(e) });
    fire({ type: "job", status: "running", podcast: "https://youtu.be/AAAAAAAAAAA", trozos: 1 });
    fire({ type: "finished", ok: 0, total: 1 });
    out.siFallaSiguen = !!localStorage.getItem("viralshorts.trozos");
    fire({ type: "finished", ok: 1, total: 1 });
    out.alSalirSeOlvidan = !localStorage.getItem("viralshorts.trozos");
    fire({ type: "job", status: "done" });

    // Borrar una frase entera de los subtitulos la quita.
    await openEditor({ ruta, origen: "https://youtu.be/CCCCCCCCCCC", titulo: "C", duracion: 100 });
    ED.mode = "retoque";
    const palabras = ["Hola.", "Esto", "sobra.", "Adios."].map((text, i) => ({ text, start: i * 2, end: i * 2 + 1 }));
    ED.rt = { id: "x", clip: { inicio: 0, fin: 8 }, words: palabras, known: [0, 8], dirty: false, version: 1, key: "", blocks: [], now: -1 };
    ED.sel = [0, 8];
    edApplyMode(); edPaintSubs(); edPaintWords();
    const cajas = $("ed-subs").querySelectorAll("textarea");
    const escribir = (caja, texto) => { caja.value = texto; caja.dispatchEvent(new Event("input", { bubbles: true })); };
    const todas = () => ED.rt.words.map(w => w.text).join(" ");
    [...cajas].filter(c => /Esto|sobra/.test(c.value)).forEach(c => escribir(c, ""));
    out.borraFrase = todas() === "Hola. Adios." && $("ed-words-text").querySelectorAll(".ed-w").length === 2;
    escribir([...cajas].find(c => c.value === ""), "Vuelve");
    out.reescribeFrase = todas() === "Hola. Vuelve Adios.";
    closeEditor();

    // Subir varios: si uno falla, reintentar no repite los que ya subieron.
    const items = [1, 2, 3].map(n => ({ id: "r/short_" + n + ".mp4", titulo: "S" + n }));
    openYtPlan(items, false);
    let fallar = true;
    answer = async (path, body) => { if (path === "/api/youtube/upload" && fallar && body.id.includes("short_2")) throw new Error("cuota"); return { ok: true }; };
    calls.length = 0;
    await ypGo();
    out.avisaDelFallo = $("yp-msg").textContent.includes("cuota") && $("yt-plan").open && !$("yp-go").disabled;
    fallar = false;
    await ypGo();
    out.sinDuplicados = calls.filter(c => c.path === "/api/youtube/upload").map(c => c.body.id.match(/\\d/)[0]).join("") === "1223";
    answer = async () => ({ ok: true });

    // Un doble clic no lanza dos trabajos.
    await wait(800);                 // que se suelte el seguro del montaje de antes
    calls.length = 0;
    $("podcast").value = "p.mp4"; $("background").value = "b.mp4";
    launch(false); launch(false);
    await wait(50);
    out.unSoloTrabajo = calls.filter(c => c.path === "/api/run").length === 1;
    await wait(800);

    // Con la duracion al reves se avisa y no se lanza nada.
    calls.length = 0;
    $("min_duration").value = 50; $("max_duration").value = 20; presetFromFields();
    await launchNow(false);
    out.duracionAlReves = calls.length === 0 && $("banner").textContent.includes("al revés");
    clearBanner($("banner"));

    // Unos ajustes a medida no dejan marcada una opcion que no es, tampoco al volver a abrir.
    $("min_duration").value = 33; $("max_duration").value = 77; presetFromFields(); saveForm();
    setRadio("length", "normal");
    loadForm();
    out.duracionAMedida = radio("length") === "" && $("chk-what-d").textContent.includes("de 33 a 77 s");
    setRadio("length", "normal"); applyPresets(); saveForm();

    // Reintentar con cookies repite lo que fallo, no lo ultimo de «Crear».
    calls.length = 0;
    await retryWithCookies("firefox", "Firefox");
    out.reintento = calls.length === 1 && calls[0].path === "/api/retry" && calls[0].body.cookies === "firefox";
    $("st_cookies").value = ""; saveForm();

    // Si la conexion se corta y vuelve, no se pierde lo que se estaba escribiendo ni se cambia de pantalla.
    fire({ type: "plan", ruta: "p.json", clips: [{ n: 1, seleccionado: true, titulo: "Uno", gancho: "", hashtags: [], palabras: "hola", marca: "0:01", duracion: 30, puntuacion: 1, recorte: { inicio: 0, fin: 0 } }] });
    document.querySelector('.review [data-role="titulo"]').value = "A medio escribir";
    go("ajustes");
    fire({ type: "hello", status: "running", plan: { ruta: "p.json", clips: PLAN.clips }, live: [{ t: 1, texto: "una" }], notices: [], queue: [], clips: [], env: {} });
    fire({ type: "hello", status: "running", plan: { ruta: "p.json", clips: PLAN.clips }, live: [{ t: 1, texto: "una" }], notices: [], queue: [], clips: [], env: {} });
    out.reconecta = VIEW === "ajustes" && document.querySelector('.review [data-role="titulo"]').value === "A medio escribir" && $("live-lines").children.length === 1;
    fire({ type: "job", status: "done" });

    out.bot = explain("ERROR: Robot Wars episode failed").title === "No se ha podido generar";
    out.cookies = explain("Sign in to confirm you're not a bot. Use --cookies for authentication").action === "cookies";
    addBgExtra("otro.mp4");
    $("clear").click();
    out.empezarDeNuevo = bgExtras().length === 0 && $("podcast").value === "";
  } finally { post = realPost; }
  return out;
})()`);
check('un segundo pódcast descargado no hereda video ni trozos del primero', arreglos.otroPodcast && arreglos.vuelveAlPrimero);
check('los trozos elegidos se guardan hasta que se montan bien', arreglos.montaTrozos && arreglos.sinPerderlos && arreglos.siFallaSiguen && arreglos.alSalirSeOlvidan);
check('borrar una frase entera de los subtitulos la quita', arreglos.borraFrase && arreglos.reescribeFrase);
check('reintentar una subida a YouTube no duplica videos', arreglos.avisaDelFallo && arreglos.sinDuplicados);
check('un doble clic lanza un solo trabajo', arreglos.unSoloTrabajo);
check('una duracion al reves se avisa antes de lanzar', arreglos.duracionAlReves);
check('una duracion a medida no marca otra opcion', arreglos.duracionAMedida);
check('reintentar con cookies repite lo que fallo', arreglos.reintento);
check('al volver la conexion no se pierde lo escrito ni se salta de pantalla', arreglos.reconecta);
check('los errores de YouTube se explican por lo que son', arreglos.bot && arreglos.cookies);
check('«Empezar de nuevo» quita tambien los fondos de mas', arreglos.empezarDeNuevo);

// ------------------------------------------------------------ biblioteca
const lib = await run(`(async () => {
  await loadLibrary();
  const out = { total: LIB.length, tarjetas: document.querySelectorAll("#results .result").length };
  if (LIB.length) {
    $("lib-search").value = "zzzz-no-existe"; $("lib-search").dispatchEvent(new Event("input"));
    out.filtra = [...document.querySelectorAll("#results .result")].every(c => c.hidden) && !$("lib-none").hidden;
    $("lib-search").value = ""; $("lib-search").dispatchEvent(new Event("input"));
    out.vuelve = [...document.querySelectorAll("#results .result")].every(c => !c.hidden);
    const botones = [...document.querySelector("#results .result .foot").querySelectorAll(".btn")];
    const tarjeta = document.querySelector("#results .result").getBoundingClientRect();
    out.caben = botones.every(b => b.getBoundingClientRect().right <= tarjeta.right + 1);
  }
  return out;
})()`);
check('la biblioteca pinta las tarjetas', lib.tarjetas === lib.total);
if (lib.total) {
  check('la busqueda filtra y se puede quitar', lib.filtra && lib.vuelve);
  check('los botones caben en la tarjeta', lib.caben);
}

// ------------------------------------------------------------ colores y accesibilidad basica
const a11y = await run(`(() => {
  const sinNombre = [...document.querySelectorAll("button, input, select, textarea")].filter(el => {
    if (el.type === "hidden" || el.closest("[hidden]")) return false;
    const label = el.getAttribute("aria-label") || el.title || el.textContent.trim() || (el.id && document.querySelector('label[for="' + el.id + '"]')) || el.closest("label") || el.placeholder;
    return !label;
  }).map(el => el.id || el.outerHTML.slice(0, 60));
  return { sinNombre };
})()`);
check('todos los controles visibles tienen nombre', a11y.sinNombre.length === 0, a11y.sinNombre.join(', '));

check('no hay errores de JavaScript en la consola', consoleErrors.length === 0, consoleErrors.join(' | ').slice(0, 300));

// ------------------------------------------------------------ informe
ws.close();
browser.kill();
const fallos = results.filter((r) => !r.ok);
for (const r of results) console.log(`${r.ok ? 'OK   ' : 'FALLA'} ${r.name}${r.ok || !r.detail ? '' : '  -> ' + r.detail}`);
console.log(`\n${results.length - fallos.length} de ${results.length} comprobaciones bien.`);
process.exit(fallos.length ? 1 : 0);
