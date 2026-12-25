package com.nocap.mobile.ui

/**
 * Which alert sequence numbers of one stream were already handled. After a wake the socket can deliver
 * alert 102 before the HTTP bootstrap delivers 101, so a single high-water mark would lose 101.
 *
 * An alert is new when its number is above [floor] and not in [seen]. The floor trails the highest number
 * seen by [CAPACITY], which also bounds [seen] to [CAPACITY] entries.
 */
internal class AlertSeqWindow private constructor(val floor: ULong, val seen: Set<ULong>) {
    fun isNew(seq: ULong): Boolean = seq > floor && seq !in seen

    fun plus(seqs: Collection<ULong>): AlertSeqWindow {
        val added = seqs.filter(::isNew)
        return if (added.isEmpty()) this else of(floor, seen + added)
    }

    /** `floor;first-last,single`, with consecutive numbers joined. */
    fun encode(): String {
        val runs = mutableListOf<Pair<ULong, ULong>>()
        for (seq in seen.sorted()) {
            val last = runs.lastOrNull()
            if (last != null && last.second + 1uL == seq) runs[runs.lastIndex] = last.first to seq else runs += seq to seq
        }
        return "$floor;" + runs.joinToString(",") { (first, last) -> if (first == last) "$first" else "$first-$last" }
    }

    override fun equals(other: Any?) = other is AlertSeqWindow && floor == other.floor && seen == other.seen
    override fun hashCode() = 31 * floor.hashCode() + seen.hashCode()
    override fun toString() = "AlertSeqWindow(${encode()})"

    companion object {
        const val CAPACITY = 256

        /** Everything up to [floor] counts as handled. Also how a cursor saved by an older version is read. */
        fun startingAt(floor: ULong) = AlertSeqWindow(floor, emptySet())

        private fun of(floor: ULong, seen: Set<ULong>): AlertSeqWindow {
            val max = seen.maxOrNull() ?: return startingAt(floor)
            val capacity = CAPACITY.toULong()
            val raised = if (max > capacity) maxOf(floor, max - capacity) else floor
            return AlertSeqWindow(raised, seen.filterTo(HashSet()) { it > raised })
        }

        /** Null when [raw] is missing or was not written by [encode]. */
        fun decode(raw: String?): AlertSeqWindow? {
            val parts = raw?.split(';')?.takeIf { it.size == 2 } ?: return null
            val floor = parts[0].toULongOrNull() ?: return null
            val seen = HashSet<ULong>()
            if (parts[1].isNotEmpty()) for (run in parts[1].split(',')) {
                val ends = run.split('-')
                val first = ends[0].toULongOrNull() ?: return null
                val last = if (ends.size == 1) first else ends[1].toULongOrNull() ?: return null
                if (ends.size > 2 || last < first || last - first >= CAPACITY.toULong()) return null
                for (seq in first..last) seen += seq
                if (seen.size > CAPACITY) return null
            }
            return of(floor, seen)
        }
    }
}
