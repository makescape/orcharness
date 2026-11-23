import { readFile } from 'node:fs/promises'
const path = process.argv[2]
if (!path) throw new Error('Usage: bun tools/bench/scripts/runtime-report.ts <campaign.json>')
type Run = { passed: boolean; invalid: boolean; turnErrors: string[]; tokens: number | null; seconds: number; costUsd: number | null; workers?: number; runtime?: {completion: string | null; corrections: number; reviews: number; reviewSessions?: number; compactions: number; resumes: number; reconstructions: number} }
type Result = { arm: string; case: string; repeat: number; exit: number; problem?: string | null; record: {runs: Run[]} | null }
const campaign = JSON.parse(await readFile(path, 'utf8')) as {protocol: {repeat:number; cases:string[]; arms:{id:string}[]}; arms?: {id:string}[]; results:Result[]}
// Since protocol 3 a campaign may play the configurations of one provider (`--provider`): those it lists.
const arms = campaign.arms ?? campaign.protocol.arms
const expected=campaign.protocol.repeat*campaign.protocol.cases.length*arms.length
if (campaign.results.length!==expected || campaign.results.some(r=>r.exit!==0 || r.problem || !r.record || r.record.runs.some(r=>r.invalid || r.turnErrors.length))) {
  throw new Error(`Incomplete/invalid campaign: ${campaign.results.length}/${expected}; no comparative score`)
}
const summary=(values:(number|null)[],digits=1)=>values.some(v=>v===null)?'non mesuré':`${(values.reduce<number>((s,v)=>s+v!,0)/values.length).toFixed(digits)} (${Math.min(...values as number[]).toFixed(digits)}–${Math.max(...values as number[]).toFixed(digits)})`
console.log(`Campagne complète : ${expected} passages. Moyennes et min–max sur trois répétitions, par cas. Coût API équivalent, pas facture d'abonnement.\n`)
for (const name of campaign.protocol.cases) {
  console.log(`Cas : ${name}\n\n| Configuration | Oracle | Jetons | Secondes | USD équivalent | Reviews / corrections | Sessions de relecture | Travailleurs | Compactions / reprises / reconstructions | Vérifié |\n| --- | --- | ---: | ---: | ---: | --- | ---: | ---: | --- | --- |`)
  for (const arm of arms) {
    const runs=campaign.results.filter(r=>r.case===name&&r.arm===arm.id).flatMap(r=>r.record!.runs)
    const count=(key:'reviews'|'corrections'|'compactions'|'resumes'|'reconstructions')=>runs.reduce((sum,r)=>sum+(r.runtime?.[key]??0),0)
    console.log(`| ${arm.id} | ${runs.filter(r=>r.passed).length}/${runs.length} | ${summary(runs.map(r=>r.tokens),0)} | ${summary(runs.map(r=>r.seconds))} | ${summary(runs.map(r=>r.costUsd),3)} | ${count('reviews')} / ${count('corrections')} | ${runs.some(r=>r.runtime?.reviewSessions===undefined)?'non mesuré':runs.reduce((s,r)=>s+r.runtime!.reviewSessions!,0)} | ${runs.reduce((s,r)=>s+(r.workers??0),0)} | ${count('compactions')} / ${count('resumes')} / ${count('reconstructions')} | ${runs.every(r=>r.runtime?.completion==null) ? 'sans revue' : `${runs.filter(r=>r.runtime?.completion==='verified').length}/${runs.length}`} |`)
  }
  console.log('')
}
